use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle, Image, SharedPixelBuffer};

use super::{desk, Desk, Look};
use crate::{SearchBar, SettingsDesk, Theme};

type Rgb = [u8; 3];

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Style {
    accent: Option<Rgb>,
    tint: Option<Rgb>,
    strength: u8,
    wallpaper: Option<PathBuf>,
    fill: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    draft: RefCell<Option<Style>>,
    wallpaper: RefCell<Option<(PathBuf, Image)>>,
    pending: RefCell<Option<PathBuf>>,
    request: Cell<u64>,
}

fn hex(text: &str) -> Result<Option<Rgb>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Enter a six-digit color such as #7C5CFF, or leave it blank.");
    }
    let number = u32::from_str_radix(digits, 16).map_err(|_| "Enter a six-digit hex color.")?;
    Ok(Some([
        (number >> 16) as u8,
        (number >> 8) as u8,
        number as u8,
    ]))
}

fn label(color: Option<Rgb>) -> String {
    color.map_or_else(String::new, |[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}"))
}

fn mix(a: Rgb, b: Rgb, amount: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 * (1. - amount) + b[i] as f32 * amount).round() as u8)
}

fn luminance([r, g, b]: Rgb) -> f32 {
    let linear = |value: u8| {
        let value = value as f32 / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn readable_accent(rgb: Rgb, surface: Rgb, dark: bool) -> (Rgb, Rgb) {
    let toward = if dark { [255; 3] } else { [0; 3] };
    let accent = (0..=20)
        .map(|step| mix(rgb, toward, step as f32 / 20.))
        .find(|color| contrast(*color, surface) >= 3.)
        .unwrap_or(toward);
    let ink = if contrast(accent, [0; 3]) >= contrast(accent, [255; 3]) {
        [0; 3]
    } else {
        [255; 3]
    };
    (accent, ink)
}

fn color([r, g, b]: Rgb) -> Color {
    Color::from_rgb_u8(r, g, b)
}

impl Editor {
    pub(super) fn paint(
        &self,
        theme: &Theme,
        sheet: &SettingsDesk,
        look: Look,
        dark: bool,
        saved: &Style,
    ) {
        let draft = self.draft.borrow();
        let style = draft.as_ref().unwrap_or(saved);
        let tint = style
            .tint
            .or_else(|| (look == Look::Rose).then_some([251, 164, 193]));
        let amount = if style.tint.is_some() {
            style.strength.min(20) as f32 / 100.
        } else if tint.is_some() {
            0.14
        } else {
            0.
        };
        let chrome = if dark {
            if look == Look::Charcoal {
                [39, 40, 43]
            } else {
                [25, 27, 34]
            }
        } else {
            [250, 250, 253]
        };
        let preset = match look {
            Look::VioletDark => Some([185, 165, 255]),
            Look::VioletLight => Some([92, 61, 195]),
            Look::Rose => Some([153, 49, 103]),
            _ => None,
        };
        let accent = style.accent.or(preset);
        let tint = tint.unwrap_or(chrome);
        let (amount, accent_color, ink) = styled_colors(chrome, tint, amount, accent, dark);
        theme.set_charcoal(look == Look::Charcoal);
        theme.set_personal_accent(accent.is_some());
        theme.set_personal_accent_color(color(accent_color));
        theme.set_personal_accent_ink(color(ink));
        theme.set_surface_tint(color(tint));
        theme.set_surface_strength(amount);
        theme.set_wallpaper_fill(style.fill);
        let image = self.wallpaper.borrow();
        theme.set_wallpaper(
            image
                .as_ref()
                .filter(|(path, _)| style.wallpaper.as_ref() == Some(path))
                .map(|(_, image)| image.clone())
                .unwrap_or_default(),
        );
        sheet.set_style_accent(label(style.accent).into());
        sheet.set_style_tint(label(style.tint).into());
        sheet.set_style_strength(i32::from(style.strength.min(20)));
        sheet.set_style_fill(style.fill);
        sheet.set_style_pending(draft.is_some());
        sheet.set_style_wallpaper(
            style
                .wallpaper
                .as_ref()
                .map(|path| {
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                })
                .unwrap_or_default()
                .into(),
        );
    }
}

fn styled_colors(
    chrome: Rgb,
    tint: Rgb,
    amount: f32,
    accent: Option<Rgb>,
    dark: bool,
) -> (f32, Rgb, Rgb) {
    let Some(accent) = accent else {
        return (amount, [0; 3], [255; 3]);
    };
    let text = if dark { [244, 245, 247] } else { [20, 20, 28] };
    for step in (0..=20).rev() {
        let amount = amount * step as f32 / 20.;
        let panel = mix(chrome, tint, amount);
        let (accent, ink) = readable_accent(accent, panel, dark);
        if contrast(text, mix(panel, accent, 0.28)) >= 4.5 || step == 0 {
            return (amount, accent, ink);
        }
    }
    unreachable!("The original untinted style is always available")
}

impl Desk {
    pub(super) fn load_wallpaper(&self) {
        let path = self
            .style
            .draft
            .borrow()
            .as_ref()
            .unwrap_or(&self.saved.borrow().style)
            .wallpaper
            .clone();
        if path.is_some() && *self.style.pending.borrow() == path {
            return;
        }
        let id = self.style.request.get().wrapping_add(1);
        self.style.request.set(id);
        self.style.pending.borrow_mut().take();
        let Some(path) = path else { return };
        if self
            .style
            .wallpaper
            .borrow()
            .as_ref()
            .is_some_and(|(loaded, _)| *loaded == path)
        {
            return;
        }
        self.style.pending.replace(Some(path.clone()));
        let weak = self.ui.clone();
        std::thread::spawn(move || {
            let image = (|| {
                if !crate::preview::can_read_local(&path) {
                    return None;
                }
                let _parents = crate::file_jobs::pin_folders(path.parent()?).ok()?;
                if !crate::preview::detected_format(&path)?.ends_with(" image") {
                    return None;
                }
                crate::preview::load_thumbnail(
                    &path,
                    24 * 1024 * 1024,
                    1280,
                    &AtomicBool::new(false),
                )
            })();
            let _ = weak.upgrade_in_event_loop(move |_| {
                let Some(desk) = desk().filter(|desk| desk.style.request.get() == id) else {
                    return;
                };
                desk.style.pending.borrow_mut().take();
                if let Some(image) = image {
                    let pixels = SharedPixelBuffer::clone_from_slice(
                        image.as_raw(),
                        image.width(),
                        image.height(),
                    );
                    desk.style
                        .wallpaper
                        .replace(Some((path, Image::from_rgba8(pixels))));
                    desk.paint(None);
                } else {
                    desk.each(|ui| {
                        ui.global::<SettingsDesk>().set_style_status(
                            "Image unavailable. Using the solid background.".into(),
                        )
                    });
                }
            });
        });
    }
}

pub(super) fn wire(ui: &SearchBar) {
    let weak = ui.as_weak();
    ui.global::<SettingsDesk>().on_edit_style(move |action| {
        let (Some(desk), Some(ui)) = (desk(), weak.upgrade()) else {
            return;
        };
        let sheet = ui.global::<SettingsDesk>();
        if action == 2 {
            let staged = desk.style.draft.borrow_mut().take().is_some();
            sheet.set_style_status("".into());
            desk.paint(None);
            if staged {
                desk.load_wallpaper();
            }
            return;
        }
        let mut next = desk
            .style
            .draft
            .borrow()
            .clone()
            .unwrap_or_else(|| desk.saved.borrow().style.clone());
        if action == 5 {
            next = Style::default();
        } else {
            let Ok(accent) = hex(&sheet.get_style_accent()) else {
                return sheet.set_style_status(
                    "Enter a six-digit accent color such as #7C5CFF, or leave it blank.".into(),
                );
            };
            let Ok(tint) = hex(&sheet.get_style_tint()) else {
                return sheet.set_style_status(
                    "Enter a six-digit tint such as #FFCCDD, or leave it blank.".into(),
                );
            };
            next.accent = accent;
            next.tint = tint;
            next.strength = sheet.get_style_strength().clamp(0, 20) as u8;
            next.fill = sheet.get_style_fill();
        }
        if action == 3 {
            crate::folder_setup::pick(&ui, "Choose a background picture", false, move |ui, result| {
                let Some(desk) = super::desk() else { return };
                let sheet = ui.global::<SettingsDesk>();
                match result {
                    Ok(Some(path)) => next.wallpaper = Some(path),
                    Ok(None) => return,
                    Err(error) => return sheet.set_style_status(error.into()),
                }
                sheet.set_style_status("".into());
                desk.style.draft.replace(Some(next));
                desk.paint(None);
                desk.load_wallpaper();
            });
            return;
        } else if action == 4 {
            next.wallpaper = None;
        }
        sheet.set_style_status("".into());
        if action == 1 {
            desk.style.draft.borrow_mut().take();
            desk.change(|saved| saved.style = next);
        } else {
            desk.style.draft.replace(Some(next));
            desk.paint(None);
        }
        desk.load_wallpaper();
    });
}

pub(super) fn mirror(source: &Theme, target: &Theme) {
    target.set_charcoal(source.get_charcoal());
    target.set_personal_accent(source.get_personal_accent());
    target.set_personal_accent_color(source.get_personal_accent_color());
    target.set_personal_accent_ink(source.get_personal_accent_ink());
    target.set_surface_tint(source.get_surface_tint());
    target.set_surface_strength(source.get_surface_strength());
}

#[test]
fn accent_keeps_visible_boundaries_and_readable_button_text() {
    for (surface, dark) in [([71, 73, 78], true), ([201, 203, 204], false)] {
        for rgb in [[1, 2, 3], [254, 253, 252], [212, 77, 27], [116, 114, 120]] {
            let (accent, ink) = readable_accent(rgb, surface, dark);
            assert!(contrast(accent, surface) >= 3.);
            assert!(contrast(accent, ink) >= 4.5);
        }
    }
    assert!(hex("éabcd").is_err());
    assert_eq!(hex("#7c5cff"), Ok(Some([124, 92, 255])));
    let chrome = [39, 40, 43];
    let white = [255; 3];
    let (amount, accent, _) = styled_colors(chrome, white, 0.2, Some(white), true);
    assert!(
        contrast(
            [244, 245, 247],
            mix(mix(chrome, white, amount), accent, 0.28)
        ) >= 4.5
    );
}
