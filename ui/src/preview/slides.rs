//! Draws PowerPoint slides without PowerPoint. It covers backgrounds, shapes, pictures,
//! tables and text. Charts, SmartArt and effects need the Office view.
use std::{collections::HashMap, fs::File, ptr::null_mut};

use anyhow::{ensure, Context, Result};
use image::RgbaImage;
use quick_xml::{events::Event, Reader};
use windows_sys::Win32::Graphics::Gdi::*;

use super::office::{archive, attribute, entity, part, relations, Zip};

/// Shapes are drawn larger and averaged down, because GDI does not smooth edges.
const SMOOTH: u32 = 2;
const EMU: f64 = 9525.;

#[derive(Default, Clone)]
struct Node { name: String, attributes: Vec<(String, String)>, children: Vec<Node>, text: String }

impl Node {
    fn parse(xml: &[u8]) -> Result<Node> {
        let mut reader = Reader::from_reader(xml);
        let mut buffer = Vec::new();
        let mut stack = vec![Node::default()];
        let mut total = 0;
        loop {
            match reader.read_event_into(&mut buffer)? {
                Event::Start(tag) => {
                    ensure!(stack.len() < 64, "Slide is nested too deeply");
                    stack.push(Self::open(&tag));
                    total += 1;
                }
                Event::Empty(tag) => { stack.last_mut().context("Unbalanced slide")?.children.push(Self::open(&tag)); total += 1; }
                Event::Text(text) => stack.last_mut().context("Unbalanced slide")?.text.push_str(&text.decode()?),
                Event::GeneralRef(name) => stack.last_mut().context("Unbalanced slide")?.text.push_str(&entity(&name)),
                Event::End(_) => {
                    let node = stack.pop().context("Unbalanced slide")?;
                    stack.last_mut().context("Unbalanced slide")?.children.push(node);
                }
                Event::Eof => break,
                _ => {}
            }
            ensure!(total < 60_000, "Slide is too complex");
            buffer.clear();
        }
        ensure!(stack.len() == 1, "Unbalanced slide");
        Ok(stack.remove(0))
    }

    fn open(tag: &quick_xml::events::BytesStart) -> Node {
        let attributes = tag.attributes().flatten().map(|item| {
            let name = String::from_utf8_lossy(item.key.as_ref()).into_owned();
            let local = attribute(tag, item.key.local_name().as_ref()).unwrap_or_default();
            // Relationship ids share their local name with shape ids.
            (name.clone(), if name.contains(':') { String::from_utf8_lossy(&item.value).into_owned() } else { local })
        }).collect();
        Node { name: String::from_utf8_lossy(tag.local_name().as_ref()).into_owned(), attributes, ..Node::default() }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
    fn number(&self, name: &str) -> Option<f64> { self.get(name)?.parse().ok().filter(|value: &f64| value.is_finite()) }
    fn child(&self, name: &str) -> Option<&Node> { self.children.iter().find(|node| node.name == name) }
    fn path(&self, names: &[&str]) -> Option<&Node> { names.iter().try_fold(self, |node, name| node.child(name)) }
}

type Color = [u8; 3];

#[derive(Clone)]
struct Layer { root: Node, links: HashMap<String, String> }

pub(super) struct Deck {
    zip: Zip,
    width: f64,
    height: f64,
    slides: Vec<String>,
    colors: HashMap<String, Color>,
    fonts: [String; 2],
    layers: HashMap<String, Option<Layer>>,
}

fn join(base: &str, target: &str) -> String {
    if let Some(root) = target.strip_prefix('/') { return root.into(); }
    let mut parts: Vec<&str> = base.split('/').collect();
    parts.pop();
    for step in target.split('/') {
        match step { ".." => { parts.pop(); } "." | "" => {} step => parts.push(step) }
    }
    parts.join("/")
}

fn hex(value: &str) -> Option<Color> {
    let value = u32::from_str_radix(value.get(..6)?, 16).ok()?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

fn in_order(main: &Node, links: &[(String, String, String)]) -> Vec<String> {
    let find = |id: &str| links.iter().find(|link| link.0 == id).map(|link| join("ppt/presentation.xml", &link.1));
    main.child("sldIdLst").into_iter().flat_map(|list| &list.children)
        .filter_map(|slide| find(slide.get("r:id")?)).take(2_000).collect()
}

/// The parts with the text of each slide and its notes, as people see them in PowerPoint.
pub(crate) fn text_parts(zip: &mut Zip) -> Result<Vec<Vec<String>>> {
    let main = Node::parse(&part(zip, "ppt/presentation.xml")?)?;
    let links = relations(zip, "ppt/_rels/presentation.xml.rels");
    Ok(in_order(main.child("presentation").context("No presentation")?, &links).into_iter().map(|slide| {
        let (folder, name) = slide.rsplit_once('/').unwrap_or(("", &slide));
        let notes = relations(zip, &format!("{folder}/_rels/{name}.rels")).into_iter()
            .find(|link| link.2.ends_with("/notesSlide")).map(|link| join(&slide, &link.1));
        std::iter::once(slide.clone()).chain(notes).collect()
    }).collect())
}

impl Deck {
    pub fn open(file: File) -> Result<Self> {
        let mut zip = archive(file)?;
        let main = Node::parse(&part(&mut zip, "ppt/presentation.xml")?)?;
        let main = main.child("presentation").context("No presentation")?;
        let size = main.child("sldSz");
        let side = |name, usual| size.and_then(|size| size.number(name)).filter(|side| (100_000. ..60_000_000.).contains(side)).unwrap_or(usual);
        let (width, height) = (side("cx", 12_192_000.), side("cy", 6_858_000.));
        let links = relations(&mut zip, "ppt/_rels/presentation.xml.rels");
        let slides = in_order(main, &links);
        ensure!(!slides.is_empty(), "No slides");
        let mut deck = Self { zip, width, height, slides, colors: HashMap::new(), fonts: ["Segoe UI".into(), "Segoe UI".into()], layers: HashMap::new() };
        let theme = links.iter().find(|link| link.2.ends_with("/theme")).map_or("ppt/theme/theme1.xml".into(), |link| join("ppt/presentation.xml", &link.1));
        if let Ok(root) = part(&mut deck.zip, &theme).and_then(|xml| Node::parse(&xml)) {
            deck.read_theme(&root);
        }
        Ok(deck)
    }

    fn read_theme(&mut self, root: &Node) {
        let Some(elements) = root.path(&["theme", "themeElements"]) else { return };
        for entry in elements.child("clrScheme").into_iter().flat_map(|scheme| &scheme.children) {
            let color = entry.children.first().and_then(|value| hex(value.get("lastClr").or(value.get("val"))?));
            if let Some(color) = color { self.colors.insert(entry.name.clone(), color); }
        }
        for (slot, name) in ["majorFont", "minorFont"].into_iter().enumerate() {
            if let Some(font) = elements.path(&["fontScheme", name, "latin"]).and_then(|font| font.get("typeface")).filter(|font| !font.is_empty()) {
                self.fonts[slot] = font.into();
            }
        }
    }

    pub fn count(&self) -> usize { self.slides.len() }
    pub fn size(&self) -> (f32, f32) { ((self.width / EMU) as f32, (self.height / EMU) as f32) }

    fn layer(&mut self, name: &str) -> Option<Layer> {
        if let Some(layer) = self.layers.get(name) { return layer.clone(); }
        let layer = (|| {
            let root = Node::parse(&part(&mut self.zip, name).ok()?).ok()?.children.into_iter().next()?;
            let (folder, file) = name.rsplit_once('/')?;
            let links = relations(&mut self.zip, &format!("{folder}/_rels/{file}.rels")).into_iter()
                .flat_map(|(id, target, kind)| {
                    let target = join(name, &target);
                    let role = kind.rsplit('/').next().unwrap_or_default().to_owned();
                    [(id, target.clone()), (format!("@{role}"), target)]
                }).collect();
            Some(Layer { root, links })
        })();
        // Layouts and masters repeat. Slides are read once each.
        if !name.starts_with("ppt/slides/") && self.layers.len() < 60 { self.layers.insert(name.into(), layer.clone()); }
        layer
    }

    pub fn render(&mut self, index: usize, width: u32) -> Result<(u32, u32, Vec<u8>)> {
        let width = width.min(2_400);
        let height = ((f64::from(width) * self.height / self.width).round() as u32).clamp(1, 4_000);
        let slide = self.layer(&self.slides[index].clone()).context("This slide is damaged")?;
        let layout = slide.links.get("@slideLayout").cloned().and_then(|name| self.layer(&name));
        let master = layout.as_ref().and_then(|layout| layout.links.get("@slideMaster").cloned()).and_then(|name| self.layer(&name));
        let mut canvas = Canvas::new(width * SMOOTH, height * SMOOTH)?;
        let scale = f64::from(width * SMOOTH) / self.width;
        let stack: Vec<&Layer> = [Some(&slide), layout.as_ref(), master.as_ref()].into_iter().flatten().collect();
        let mut painter = Painter { deck: self, canvas: &mut canvas, scale, parents: &stack, depth: 0 };
        let whole = [0, 0, (width * SMOOTH) as i32, (height * SMOOTH) as i32];
        painter.canvas.fill(whole, [255; 3]);
        for layer in &stack {
            if painter.background(layer, whole) { break; }
        }
        let shows_master = |layer: &Layer| layer.root.get("showMasterSp") != Some("0");
        let mut order = vec![(&slide, true)];
        if let Some(layout) = layout.as_ref().filter(|_| shows_master(&slide)) {
            order.push((layout, false));
            if let Some(master) = master.as_ref().filter(|_| shows_master(layout)) { order.push((master, false)); }
        }
        for (layer, own) in order.into_iter().rev() {
            if let Some(tree) = layer.root.path(&["cSld", "spTree"]) {
                painter.shapes(tree, layer, own, Place { dx: 0., dy: 0., sx: 1., sy: 1. });
            }
        }
        Ok((width, height, canvas.finish()))
    }
}

#[derive(Clone, Copy)]
struct Place { dx: f64, dy: f64, sx: f64, sy: f64 }

struct Painter<'a> { deck: &'a mut Deck, canvas: &'a mut Canvas, scale: f64, parents: &'a [&'a Layer], depth: usize }

enum Fill { None, Color(Color, f64) }

impl Painter<'_> {
    fn color(&self, node: &Node) -> Option<(Color, f64)> {
        let value = node.children.iter().find(|child| child.name.ends_with("Clr"))?;
        let mut color = match value.name.as_str() {
            "srgbClr" => hex(value.get("val")?)?,
            "sysClr" => hex(value.get("lastClr")?)?,
            "schemeClr" => {
                let name = match value.get("val")? { "tx1" => "dk1", "tx2" => "dk2", "bg1" => "lt1", "bg2" => "lt2", name => name };
                *self.deck.colors.get(name).unwrap_or(&if name.starts_with("lt") { [255; 3] } else { [40, 40, 48] })
            }
            "prstClr" => match value.get("val")? { "white" => [255; 3], "red" => [255, 0, 0], "blue" => [0, 0, 255], "green" => [0, 128, 0], "yellow" => [255, 255, 0], "gray" => [128; 3], _ => [0; 3] },
            _ => return None,
        };
        let mut alpha = 1.;
        for change in &value.children {
            let amount = change.number("val").unwrap_or(100_000.) / 100_000.;
            let each = |color: Color, change: &dyn Fn(f64) -> f64| color.map(|part| change(f64::from(part)).round().clamp(0., 255.) as u8);
            match change.name.as_str() {
                "lumMod" | "shade" => color = each(color, &|part| part * amount),
                "lumOff" => color = each(color, &|part| part + 255. * amount),
                "tint" => color = each(color, &|part| 255. - (255. - part) * amount),
                "alpha" => alpha = amount.clamp(0., 1.),
                _ => {}
            }
        }
        Some((color, alpha))
    }

    /// Nothing means the shape leaves the choice to its style.
    fn fill(&self, node: &Node) -> Option<Fill> {
        node.children.iter().find_map(|child| match child.name.as_str() {
            "noFill" => Some(Fill::None),
            "solidFill" => self.color(child).map(|(color, alpha)| Fill::Color(color, alpha)),
            "gradFill" => {
                let stops: Vec<_> = child.child("gsLst")?.children.iter().filter_map(|stop| self.color(stop)).collect();
                let count = stops.len().max(1) as f64;
                let mean = |part: usize| (stops.iter().map(|stop| f64::from(stop.0[part])).sum::<f64>() / count) as u8;
                (!stops.is_empty()).then(|| Fill::Color([mean(0), mean(1), mean(2)], stops.iter().map(|stop| stop.1).sum::<f64>() / count))
            }
            _ => None,
        })
    }

    fn background(&mut self, layer: &Layer, whole: [i32; 4]) -> bool {
        let Some(node) = layer.root.path(&["cSld", "bg"]) else { return false };
        if let Some(body) = node.child("bgPr") {
            if let Some(blip) = body.child("blipFill") {
                if self.picture(blip, layer, whole) { return true; }
            }
            if let Some(Fill::Color(color, _)) = self.fill(body) { self.canvas.fill(whole, color); }
            return true;
        }
        if let Some((color, _)) = node.child("bgRef").and_then(|body| self.color(body)) { self.canvas.fill(whole, color); }
        true
    }

    fn bounds(&self, frame: &Node, place: Place) -> Option<[i32; 4]> {
        let (off, ext) = (frame.child("off")?, frame.child("ext")?);
        let limit = |value: f64| value.clamp(-20_000., 20_000.).round() as i32;
        let x = (off.number("x")? * place.sx + place.dx) * self.scale;
        let y = (off.number("y")? * place.sy + place.dy) * self.scale;
        Some([limit(x), limit(y), limit(ext.number("cx")? * place.sx * self.scale), limit(ext.number("cy")? * place.sy * self.scale)])
    }

    /// Finds the matching placeholder in the layout, then in the master.
    fn placeholders<'b>(parents: &[&'b Layer], shape: &Node) -> Vec<&'b Node> {
        let Some(own) = shape.path(&["nvSpPr", "nvPr", "ph"]) else { return Vec::new() };
        let kind = |node: &Node| match node.get("type").unwrap_or("body") { "ctrTitle" => "title".to_owned(), "subTitle" | "obj" => "body".to_owned(), kind => kind.to_owned() };
        parents.iter().skip(1).filter_map(|layer| {
            let shapes = &layer.root.path(&["cSld", "spTree"])?.children;
            let matching = |test: &dyn Fn(&Node) -> bool| shapes.iter().find(|shape| shape.path(&["nvSpPr", "nvPr", "ph"]).is_some_and(test));
            own.get("idx").and_then(|index| matching(&|ph| ph.get("idx") == Some(index))).or_else(|| matching(&|ph| kind(ph) == kind(own)))
        }).collect()
    }

    fn shapes(&mut self, tree: &Node, layer: &Layer, own: bool, place: Place) {
        if self.depth > 12 { return; }
        for shape in &tree.children {
            match shape.name.as_str() {
                "sp" | "cxnSp" => {
                    if !own && shape.path(&["nvSpPr", "nvPr", "ph"]).is_some() { continue; }
                    self.shape(shape, place);
                }
                "pic" => {
                    let bounds = shape.path(&["spPr", "xfrm"]).and_then(|frame| self.bounds(frame, place));
                    if let (Some(bounds), Some(blip)) = (bounds, shape.child("blipFill")) {
                        if !self.picture(blip, layer, bounds) { self.canvas.fill(bounds, [226, 226, 234]); }
                    }
                }
                "grpSp" => {
                    let frame = shape.path(&["grpSpPr", "xfrm"]);
                    let inner = frame.and_then(|frame| {
                        let (off, ext, from, size) = (frame.child("off")?, frame.child("ext")?, frame.child("chOff")?, frame.child("chExt")?);
                        let ratio = |out: f64, inside: f64| if inside.abs() < 1. { 1. } else { out / inside };
                        let (sx, sy) = (ratio(ext.number("cx")?, size.number("cx")?), ratio(ext.number("cy")?, size.number("cy")?));
                        Some(Place {
                            dx: place.dx + (off.number("x")? - from.number("x")? * sx) * place.sx,
                            dy: place.dy + (off.number("y")? - from.number("y")? * sy) * place.sy,
                            sx: place.sx * sx, sy: place.sy * sy,
                        })
                    }).unwrap_or(place);
                    self.depth += 1;
                    self.shapes(shape, layer, own, inner);
                    self.depth -= 1;
                }
                "graphicFrame" => {
                    let Some(bounds) = shape.child("xfrm").and_then(|frame| self.bounds(frame, place)) else { continue };
                    match shape.path(&["graphic", "graphicData", "tbl"]) {
                        Some(table) => self.table(table, bounds),
                        None => {
                            self.canvas.fill(bounds, [238, 238, 244]);
                            let run = Run { text: "Chart or diagram. Use the Office view.".into(), size: 14., color: [90, 92, 104], font: "Segoe UI".into(), ..Run::default() };
                            self.canvas.write(&[Paragraph { runs: vec![run], align: 1, ..Paragraph::default() }], bounds, 1, 1., self.scale);
                        }
                    }
                }
                "AlternateContent" => if let Some(choice) = shape.child("Fallback").or(shape.child("Choice")) {
                    self.depth += 1;
                    self.shapes(choice, layer, own, place);
                    self.depth -= 1;
                },
                _ => {}
            }
        }
    }

    fn shape(&mut self, shape: &Node, place: Place) {
        let parents = Self::placeholders(self.parents, shape);
        let Some(body) = shape.child("spPr") else { return };
        let frame = body.child("xfrm").or_else(|| parents.iter().find_map(|parent| parent.path(&["spPr", "xfrm"])));
        let Some(bounds) = frame.and_then(|frame| self.bounds(frame, place)) else { return };
        let style = |name: &str| shape.path(&["style", name]);
        let fill = self.fill(body).or_else(|| parents.iter().find_map(|parent| self.fill(parent.child("spPr")?)))
            .or_else(|| style("fillRef").filter(|fill| fill.get("idx") != Some("0")).and_then(|fill| self.color(fill)).map(|(color, alpha)| Fill::Color(color, alpha)));
        let line = body.child("ln");
        let stroke = match line.and_then(|line| self.fill(line)) {
            Some(Fill::Color(color, _)) => Some(color),
            Some(Fill::None) => None,
            None => style("lnRef").filter(|line| line.get("idx") != Some("0")).and_then(|line| self.color(line)).map(|(color, _)| color),
        };
        let thick = (line.and_then(|line| line.number("w")).unwrap_or(9_525.) * self.scale).round().clamp(1., 200.) as i32;
        let geometry = body.child("prstGeom").and_then(|geometry| geometry.get("prst")).unwrap_or(if body.child("custGeom").is_some() { "custom" } else { "rect" });
        let flip = frame.is_some_and(|frame| (frame.get("flipV") == Some("1")) != (frame.get("flipH") == Some("1")));
        // Angles are in 60,000ths of a degree.
        self.canvas.tilt = frame.and_then(|frame| frame.number("rot")).unwrap_or(0.) / 60_000.;
        self.canvas.turn(bounds, self.canvas.tilt);
        // Free-form outlines are left out rather than drawn as a wrong box.
        if geometry != "custom" {
            self.canvas.shape(geometry, bounds, match fill { Some(Fill::Color(color, alpha)) => Some((color, alpha)), _ => None }, stroke, thick, flip);
        }
        if let Some(text) = shape.child("txBody") {
            self.text(text, bounds, shape, &parents, style("fontRef").and_then(|font| self.color(font)).map(|(color, _)| color));
        }
        self.canvas.tilt = 0.;
        self.canvas.turn(bounds, 0.);
    }

    fn text(&mut self, body: &Node, bounds: [i32; 4], shape: &Node, parents: &[&Node], usual: Option<Color>) -> i32 {
        let kind = shape.path(&["nvSpPr", "nvPr", "ph"]).map(|ph| ph.get("type").unwrap_or("body"));
        let title = matches!(kind, Some("title" | "ctrTitle"));
        let sets = self.parents.last().and_then(|master| master.root.child("txStyles"))
            .and_then(|styles| styles.child(if title { "titleStyle" } else if kind.is_some() { "bodyStyle" } else { "otherStyle" }));
        let bodies: Vec<&Node> = std::iter::once(body).chain(parents.iter().filter_map(|parent| parent.child("txBody"))).collect();
        let setting = |name: &str| bodies.iter().find_map(|body| body.child("bodyPr")?.get(name));
        let inset = |name, usual: f64| (setting(name).and_then(|value| value.parse::<f64>().ok()).unwrap_or(usual) * self.scale).round() as i32;
        let area = [bounds[0] + inset("lIns", 91_440.), bounds[1] + inset("tIns", 45_720.), bounds[2] - inset("lIns", 91_440.) - inset("rIns", 91_440.), bounds[3] - inset("tIns", 45_720.) - inset("bIns", 45_720.)];
        let anchor = match setting("anchor") { Some("ctr") => 1, Some("b") => 2, _ => 0 };
        let shrink = body.path(&["bodyPr", "normAutofit"]).and_then(|fit| fit.number("fontScale")).unwrap_or(100_000.) / 100_000.;
        let mut counters = [0; 9];
        let mut paragraphs = Vec::new();
        for paragraph in body.children.iter().filter(|node| node.name == "p").take(400) {
            let own = paragraph.child("pPr");
            let level = own.and_then(|own| own.number("lvl")).unwrap_or(0.).clamp(0., 8.) as usize;
            let name = format!("lvl{}pPr", level + 1);
            let levels: Vec<&Node> = own.into_iter().chain(bodies.iter().filter_map(|body| body.child("lstStyle")?.child(&name))).chain(sets.and_then(|set| set.child(&name))).collect();
            let runs_of = |node: &Node| levels.iter().filter_map(|level| level.child("defRPr")).cloned().fold(vec![node.child("rPr").cloned().unwrap_or_default()], |mut all, next| { all.push(next); all });
            let align = levels.iter().find_map(|level| level.get("algn")).map_or(0, |align| match align { "ctr" => 1, "r" => 2, _ => 0 });
            let mut runs = Vec::new();
            for node in &paragraph.children {
                let text = match node.name.as_str() { "r" | "fld" => node.child("t").map(|text| text.text.clone()).unwrap_or_default(), "br" => "\n".into(), _ => continue };
                let looks = runs_of(node);
                let find = |name: &str| looks.iter().find_map(|look| look.get(name));
                let color = looks.iter().find_map(|look| match self.fill(look) { Some(Fill::Color(color, _)) => Some(color), _ => None });
                let font = looks.iter().find_map(|look| look.child("latin")?.get("typeface")).map(str::to_owned);
                let font = match font.as_deref() { Some("+mj-lt") => self.deck.fonts[0].clone(), Some("+mn-lt") => self.deck.fonts[1].clone(), Some(font) => font.into(), None => self.deck.fonts[usize::from(!title)].clone() };
                runs.push(Run {
                    text, font, size: find("sz").and_then(|size| size.parse::<f64>().ok()).unwrap_or(1_800.).clamp(100., 40_000.) / 100. * shrink,
                    color: color.or(usual).unwrap_or_else(|| *self.deck.colors.get("dk1").unwrap_or(&[30, 30, 36])),
                    bold: matches!(find("b"), Some("1" | "true")), italic: matches!(find("i"), Some("1" | "true")),
                });
            }
            let indent = levels.iter().find_map(|level| level.number("marL")).unwrap_or(0.);
            let hanging = levels.iter().find_map(|level| level.number("indent")).unwrap_or(0.);
            let bullet = if runs.iter().all(|run| run.text.trim().is_empty()) { None } else {
                levels.iter().find_map(|level| level.children.iter().find_map(|child| match child.name.as_str() {
                    "buNone" => Some(None),
                    // Symbol fonts use private characters, so every mark becomes a dot.
                    "buChar" => Some(Some("•".to_owned())),
                    "buAutoNum" => { counters[level_index(level)] += 1; Some(Some(format!("{}.", counters[level_index(level)]))) }
                    _ => None,
                })).flatten()
            };
            fn level_index(level: &Node) -> usize { level.number("lvl").unwrap_or(0.).clamp(0., 8.) as usize }
            let before = levels.iter().find_map(|level| level.path(&["spcBef", "spcPts"])?.number("val")).unwrap_or(0.) / 100. * shrink;
            if runs.is_empty() {
                let size = paragraph.child("endParaRPr").and_then(|end| end.number("sz")).unwrap_or(1_800.) / 100. * shrink;
                runs.push(Run { text: " ".into(), size, font: "Segoe UI".into(), ..Run::default() });
            }
            paragraphs.push(Paragraph { runs, align, indent, hanging, bullet, before });
        }
        let around = inset("tIns", 45_720.) + inset("bIns", 45_720.);
        let turn = match setting("vert") { Some("vert" | "eaVert") => 90., Some("vert270") => -90., _ => 0. };
        if turn == 0. { return around + self.canvas.write(&paragraphs, area, anchor, 1., self.scale); }
        // Sideways text is laid out in a box turned about the same center.
        let [x, y, w, h] = area;
        let turned = [x + (w - h) / 2, y + (h - w) / 2, h, w];
        self.canvas.turn(area, self.canvas.tilt + turn);
        let height = self.canvas.write(&paragraphs, turned, anchor, 1., self.scale);
        self.canvas.turn(bounds, self.canvas.tilt);
        around + height
    }

    fn table(&mut self, table: &Node, bounds: [i32; 4]) {
        let columns: Vec<i32> = table.child("tblGrid").into_iter().flat_map(|grid| &grid.children).filter_map(|column| Some((column.number("w")? * self.scale) as i32)).take(60).collect();
        let mut y = bounds[1];
        for (line, row) in table.children.iter().filter(|node| node.name == "tr").take(200).enumerate() {
            let mut height = (row.number("h").unwrap_or(370_000.) * self.scale).clamp(1., 20_000.) as i32;
            let covered = |cell: &Node, name: &str| matches!(cell.get(name), Some("1" | "true"));
            let mut cells = Vec::new();
            let mut x = bounds[0];
            for (column, cell) in row.children.iter().filter(|node| node.name == "tc").enumerate().take(columns.len()) {
                let span = cell.number("gridSpan").unwrap_or(1.).clamp(1., 60.) as usize;
                let width: i32 = columns[column..].iter().take(span).sum();
                if !covered(cell, "hMerge") { cells.push((cell, x, width)); }
                x += columns[column];
            }
            // Rows grow to hold their text, as they do in PowerPoint.
            self.canvas.dry = true;
            for (cell, x, width) in &cells {
                if let Some(body) = cell.child("txBody").filter(|_| !covered(cell, "vMerge")) {
                    height = height.max(self.text(body, [*x, y, *width, height], &Node::default(), &[], None));
                }
            }
            self.canvas.dry = false;
            for (cell, x, width) in cells {
                let area = [x, y, width, height];
                let accent = *self.deck.colors.get("accent1").unwrap_or(&[90, 63, 208]);
                let fill = match cell.child("tcPr").and_then(|look| self.fill(look)) {
                    Some(Fill::Color(color, _)) => Some(color),
                    Some(Fill::None) => None,
                    None => Some(if line == 0 { accent } else { accent.map(|part| if line % 2 == 1 { 225 + part / 9 } else { 240 + part / 17 }) }),
                };
                if let Some(fill) = fill { self.canvas.shape("rect", area, Some((fill, 1.)), Some([255; 3]), 1, false); }
                if let Some(body) = cell.child("txBody").filter(|_| !covered(cell, "vMerge")) { self.text(body, area, &Node::default(), &[], (line == 0).then_some([255; 3])); }
            }
            y += height;
        }
    }

    fn picture(&mut self, fill: &Node, layer: &Layer, bounds: [i32; 4]) -> bool {
        let Some(name) = fill.child("blip").and_then(|blip| blip.get("r:embed")).and_then(|id| layer.links.get(id)) else { return false };
        let Ok(bytes) = part(&mut self.deck.zip, name) else { return false };
        let Some(image) = image::guess_format(&bytes).ok().and_then(|format| super::decode_image(&bytes, format)) else { return false };
        let crop = |name| fill.child("srcRect").and_then(|crop| crop.number(name)).unwrap_or(0.).clamp(0., 99_000.) / 100_000.;
        let (width, height) = (f64::from(image.width()), f64::from(image.height()));
        let (left, top) = ((width * crop("l")) as u32, (height * crop("t")) as u32);
        let wide = ((width * (1. - crop("l") - crop("r"))) as u32).clamp(1, image.width() - left.min(image.width() - 1));
        let tall = ((height * (1. - crop("t") - crop("b"))) as u32).clamp(1, image.height() - top.min(image.height() - 1));
        let image = image::imageops::crop_imm(&image, left, top, wide, tall).to_image();
        self.canvas.picture(&image, bounds);
        true
    }
}

#[derive(Default, Clone)]
struct Run { text: String, font: String, size: f64, color: Color, bold: bool, italic: bool }
#[derive(Default)]
struct Paragraph { runs: Vec<Run>, align: u8, indent: f64, hanging: f64, bullet: Option<String>, before: f64 }

struct Canvas { dc: HDC, bitmap: HBITMAP, bits: *mut u8, width: i32, height: i32, fonts: HashMap<(String, i32, bool, bool), HFONT>, dry: bool, tilt: f64 }

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            self.fonts.values().for_each(|font| { DeleteObject(*font); });
        }
    }
}

fn rgb(color: Color) -> u32 { u32::from(color[0]) | u32::from(color[1]) << 8 | u32::from(color[2]) << 16 }

impl Canvas {
    fn new(width: u32, height: u32) -> Result<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            ensure!(!dc.is_null(), "No drawing surface");
            let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: width as i32, biHeight: -(height as i32), biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() { DeleteDC(dc); anyhow::bail!("No drawing surface"); }
            SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as _);
            Ok(Self { dc, bitmap, bits: bits.cast(), width: width as i32, height: height as i32, fonts: HashMap::new(), dry: false, tilt: 0. })
        }
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    /// Draws everything that follows at an angle about the center of an area. Zero ends it.
    fn turn(&mut self, [x, y, w, h]: [i32; 4], degrees: f64) {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let (cx, cy) = (f64::from(x) + f64::from(w) / 2., f64::from(y) + f64::from(h) / 2.);
        let matrix = XFORM {
            eM11: cos as f32, eM12: sin as f32, eM21: -sin as f32, eM22: cos as f32,
            eDx: (cx - cos * cx + sin * cy) as f32, eDy: (cy - sin * cx - cos * cy) as f32,
        };
        unsafe {
            SetGraphicsMode(self.dc, GM_ADVANCED as _);
            SetWorldTransform(self.dc, &matrix);
        }
    }

    fn fill(&mut self, area: [i32; 4], color: Color) { self.shape("rect", area, Some((color, 1.)), None, 1, false); }

    fn shape(&mut self, kind: &str, [x, y, w, h]: [i32; 4], fill: Option<(Color, f64)>, stroke: Option<Color>, thick: i32, flip: bool) {
        // A see-through fill is mixed with white, which suits most slides.
        let fill = fill.filter(|fill| fill.1 > 0.02).map(|(color, alpha)| color.map(|part| (f64::from(part) * alpha + 255. * (1. - alpha)) as u8));
        unsafe {
            let line = matches!(kind, "line") || kind.contains("Connector");
            let brush = match fill { Some(color) if !line => CreateSolidBrush(rgb(color)), _ => null_mut() };
            let pen = match stroke { Some(color) => CreatePen(PS_SOLID, thick, rgb(color)), None => null_mut() };
            let old_brush = SelectObject(self.dc, if brush.is_null() { GetStockObject(NULL_BRUSH) } else { brush });
            let old_pen = SelectObject(self.dc, if pen.is_null() { GetStockObject(NULL_PEN) } else { pen });
            let edge = i32::from(pen.is_null());
            match kind {
                _ if line => {
                    let (from, to) = if flip { (y + h, y) } else { (y, y + h) };
                    MoveToEx(self.dc, x, from, null_mut());
                    LineTo(self.dc, x + w, to);
                }
                "ellipse" => { Ellipse(self.dc, x, y, x + w + edge, y + h + edge); }
                "roundRect" | "round2SameRect" | "flowChartAlternateProcess" => { let round = w.min(h) / 3; RoundRect(self.dc, x, y, x + w + edge, y + h + edge, round, round); }
                _ => {
                    let points: Option<&[(i32, i32)]> = match kind {
                        "triangle" => Some(&[(50, 0), (100, 100), (0, 100)]),
                        "rtTriangle" => Some(&[(0, 0), (100, 100), (0, 100)]),
                        "diamond" | "flowChartDecision" => Some(&[(50, 0), (100, 50), (50, 100), (0, 50)]),
                        "hexagon" => Some(&[(25, 0), (75, 0), (100, 50), (75, 100), (25, 100), (0, 50)]),
                        "rightArrow" => Some(&[(0, 25), (60, 25), (60, 0), (100, 50), (60, 100), (60, 75), (0, 75)]),
                        "leftArrow" => Some(&[(100, 25), (40, 25), (40, 0), (0, 50), (40, 100), (40, 75), (100, 75)]),
                        "downArrow" => Some(&[(25, 0), (75, 0), (75, 60), (100, 60), (50, 100), (0, 60), (25, 60)]),
                        "chevron" => Some(&[(0, 0), (70, 0), (100, 50), (70, 100), (0, 100), (30, 50)]),
                        "homePlate" => Some(&[(0, 0), (75, 0), (100, 50), (75, 100), (0, 100)]),
                        "parallelogram" => Some(&[(25, 0), (100, 0), (75, 100), (0, 100)]),
                        _ => None,
                    };
                    match points {
                        Some(points) => {
                            let points: Vec<_> = points.iter().map(|(px, py)| windows_sys::Win32::Foundation::POINT { x: x + w * px / 100, y: y + h * py / 100 }).collect();
                            Polygon(self.dc, points.as_ptr(), points.len() as i32);
                        }
                        None => { Rectangle(self.dc, x, y, x + w + edge, y + h + edge); }
                    }
                }
            }
            SelectObject(self.dc, old_brush);
            SelectObject(self.dc, old_pen);
            if !brush.is_null() { DeleteObject(brush); }
            if !pen.is_null() { DeleteObject(pen); }
        }
    }

    fn picture(&mut self, image: &RgbaImage, [x, y, w, h]: [i32; 4]) {
        if w <= 0 || h <= 0 || w > 12_000 || h > 12_000 { return; }
        let image = image::imageops::thumbnail(image, w as u32, h as u32);
        let (width, height) = (self.width, self.height);
        let bytes = self.bytes();
        for (px, py, pixel) in image.enumerate_pixels() {
            let (px, py) = (x + px as i32, y + py as i32);
            if px < 0 || py < 0 || px >= width || py >= height { continue; }
            let at = (py * width + px) as usize * 4;
            let alpha = u32::from(pixel[3]);
            for (out, part) in [(0, 2), (1, 1), (2, 0)] {
                bytes[at + out] = ((u32::from(pixel[part]) * alpha + u32::from(bytes[at + out]) * (255 - alpha)) / 255) as u8;
            }
        }
    }

    fn select(&mut self, run: &Run, scale: f64) -> i32 {
        // One point is 12,700 slide units.
        let height = (run.size * 12_700. * scale).round().clamp(2., 2_000.) as i32;
        let dc = self.dc;
        let font = *self.fonts.entry((run.font.clone(), height, run.bold, run.italic)).or_insert_with(|| {
            let name: Vec<u16> = run.font.encode_utf16().take(31).chain(Some(0)).collect();
            unsafe { CreateFontW(-height, 0, 0, 0, if run.bold { 700 } else { 400 }, u32::from(run.italic), 0, 0, DEFAULT_CHARSET as _, OUT_TT_PRECIS as _, CLIP_DEFAULT_PRECIS as _, ANTIALIASED_QUALITY as _, 0, name.as_ptr()) }
        });
        unsafe {
            SelectObject(dc, font);
            let mut metrics = TEXTMETRICW::default();
            GetTextMetricsW(dc, &mut metrics);
            metrics.tmHeight
        }
    }

    fn measure(&self, text: &[u16]) -> i32 {
        let mut size = windows_sys::Win32::Foundation::SIZE::default();
        unsafe { GetTextExtentPoint32W(self.dc, text.as_ptr(), text.len() as i32, &mut size) };
        size.cx
    }

    fn write(&mut self, paragraphs: &[Paragraph], [x, y, w, h]: [i32; 4], anchor: u8, spacing: f64, scale: f64) -> i32 {
        struct Piece { run: Run, text: Vec<u16>, width: i32 }
        struct Row { pieces: Vec<Piece>, height: i32, before: i32, align: u8, indent: i32, mark: Option<(Run, i32)> }
        let mut rows = Vec::<Row>::new();
        for paragraph in paragraphs {
            let indent = (paragraph.indent * scale) as i32;
            let mut mark = paragraph.bullet.as_ref().map(|text| (Run { text: text.clone(), ..paragraph.runs[0].clone() }, (paragraph.hanging * scale) as i32));
            let start = |before, mark| Row { pieces: Vec::new(), height: 0, before, align: paragraph.align, indent, mark };
            let mut row = start((paragraph.before * 12_700. * scale) as i32, mark.take());
            let mut used = 0;
            for run in &paragraph.runs {
                let height = self.select(run, scale);
                row.height = row.height.max(height);
                for word in run.text.split_inclusive([' ', '\n']) {
                    let broken = word.ends_with('\n');
                    let text: Vec<u16> = word.trim_end_matches('\n').encode_utf16().take(2_000).collect();
                    let width = self.measure(&text);
                    let bare = if word.ends_with(' ') { width - self.measure(&[32]) } else { width };
                    if used > 0 && used + bare > w - indent {
                        rows.push(std::mem::replace(&mut row, start(0, None)));
                        row.height = height;
                        used = 0;
                    }
                    used += width;
                    row.pieces.push(Piece { run: run.clone(), text, width });
                    if broken {
                        rows.push(std::mem::replace(&mut row, start(0, None)));
                        row.height = height;
                        used = 0;
                    }
                    if rows.len() > 600 { break; }
                }
            }
            rows.push(row);
        }
        let total: i32 = rows.iter().map(|row| row.before + (f64::from(row.height) * spacing) as i32).sum();
        if self.dry { return total; }
        let mut top = y + match anchor { 1 => (h - total) / 2, 2 => h - total, _ => 0 };
        for row in rows {
            top += row.before;
            let used: i32 = row.pieces.iter().map(|piece| piece.width).sum();
            let mut left = x + row.indent + match row.align { 1 => (w - row.indent - used) / 2, 2 => w - row.indent - used, _ => 0 };
            unsafe { SetTextAlign(self.dc, TA_BASELINE) };
            let base = top + row.height * 4 / 5;
            if let Some((run, hanging)) = &row.mark {
                self.select(run, scale);
                let text: Vec<u16> = run.text.encode_utf16().collect();
                unsafe {
                    SetTextColor(self.dc, rgb(run.color));
                    TextOutW(self.dc, left + hanging.min(&0), base, text.as_ptr(), text.len() as i32);
                }
            }
            for piece in &row.pieces {
                self.select(&piece.run, scale);
                unsafe {
                    SetTextColor(self.dc, rgb(piece.run.color));
                    TextOutW(self.dc, left, base, piece.text.as_ptr(), piece.text.len() as i32);
                }
                left += piece.width;
            }
            top += (f64::from(row.height) * spacing) as i32;
            if top > self.height { break; }
        }
        total
    }

    fn finish(mut self) -> Vec<u8> {
        let (width, step) = (self.width as usize, SMOOTH as usize);
        let (columns, rows) = (width / step, self.height as usize / step);
        let bytes = self.bytes();
        let mut out = Vec::with_capacity(columns * rows * 4);
        for row in 0..rows {
            for column in 0..columns {
                let mut sum = [0u32; 3];
                for dy in 0..step {
                    let at = ((row * step + dy) * width + column * step) * 4;
                    for pixel in bytes[at..at + step * 4].chunks_exact(4) {
                        for (sum, part) in sum.iter_mut().zip([2, 1, 0]) { *sum += u32::from(pixel[part]); }
                    }
                }
                let area = (step * step) as u32;
                out.extend_from_slice(&[(sum[0] / area) as u8, (sum[1] / area) as u8, (sum[2] / area) as u8, 255]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_resolve_inside_the_package() {
        assert_eq!(join("ppt/slides/slide1.xml", "../media/a.png"), "ppt/media/a.png");
        assert_eq!(join("ppt/slides/slide1.xml", "/ppt/x.xml"), "ppt/x.xml");
        assert_eq!(join("a/b.xml", "../../../../c.xml"), "c.xml");
    }

    #[test]
    fn hostile_slides_are_refused() {
        assert!(Node::parse("<a>".repeat(100).as_bytes()).is_err());
        assert!(Node::parse("<a/>".repeat(70_000).as_bytes()).is_err());
        assert!(Node::parse(b"<a><b></a>").is_err());
    }
}
