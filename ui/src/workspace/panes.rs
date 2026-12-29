//! Where the panes of a tab are, as parts of the room for them. Every layout is cut from edge to edge, so a pane
//! that closes always leaves room that its neighbors can fill.

/// Left, top, width and height, from 0 to 1.
pub(super) type Area = [f32; 4];

pub(super) const WHOLE: Area = [0., 0., 1., 1.];
/// No pane gets narrower or lower than this.
const SMALLEST: f32 = 0.12;
const NEAR: f32 = 0.002;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    /// 0 across and 1 down.
    fn axis(self) -> usize {
        usize::from(matches!(self, Self::Top | Self::Bottom))
    }

    fn first(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// Where a tab that is dragged would go.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Aim {
    /// Beside one pane, in half of its room.
    Beside(usize, Side),
    /// Among the tabs of one pane.
    Into(usize),
    /// Along the whole side.
    Along(Side),
}

fn same(a: f32, b: f32) -> bool {
    (a - b).abs() < NEAR
}

fn end(area: &Area, axis: usize) -> f32 {
    area[axis] + area[axis + 2]
}

/// The part of `area` on one side, half as large.
pub(super) fn half(area: Area, side: Side) -> Area {
    let (axis, mut part) = (side.axis(), area);
    part[axis + 2] = area[axis + 2] / 2.;
    if !side.first() {
        part[axis] = area[axis] + part[axis + 2];
    }
    part
}

fn other(side: Side) -> Side {
    match side {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
        Side::Top => Side::Bottom,
        Side::Bottom => Side::Top,
    }
}

/// The new pane is the last one.
pub(super) fn cut(areas: &[Area], aim: Aim) -> Option<Vec<Area>> {
    let mut next = areas.to_vec();
    match aim {
        Aim::Beside(at, side) => {
            let whole = *next.get(at)?;
            next[at] = half(whole, other(side));
            next.push(half(whole, side));
        }
        Aim::Along(side) => {
            let axis = side.axis();
            for area in &mut next {
                area[axis] /= 2.;
                area[axis + 2] /= 2.;
                if side.first() {
                    area[axis] += 0.5;
                }
            }
            next.push(half(WHOLE, side));
        }
        Aim::Into(_) => return None,
    }
    next.iter().all(|area| area[2] >= SMALLEST && area[3] >= SMALLEST).then_some(next)
}

/// Takes one pane away. The neighbors that share a whole side with it take its room.
pub(super) fn close(areas: &[Area], at: usize) -> Vec<Area> {
    let mut next = areas.to_vec();
    if at >= next.len() {
        return next;
    }
    let gone = next.remove(at);
    for side in Side::ALL {
        let (axis, across) = (side.axis(), 1 - side.axis());
        let touching: Vec<usize> = (0..next.len())
            .filter(|&index| {
                let area = &next[index];
                let meets = if side.first() { same(end(area, axis), gone[axis]) } else { same(area[axis], end(&gone, axis)) };
                meets && area[across] > gone[across] - NEAR && end(area, across) < end(&gone, across) + NEAR
            })
            .collect();
        let covered: f32 = touching.iter().map(|&index| next[index][across + 2]).sum();
        if touching.is_empty() || !same(covered, gone[across + 2]) {
            continue;
        }
        for index in touching {
            if !side.first() {
                next[index][axis] = gone[axis];
            }
            next[index][axis + 2] += gone[axis + 2];
        }
        return next;
    }
    row(next.len())
}

/// Equal parts beside each other.
fn row(count: usize) -> Vec<Area> {
    (0..count).map(|index| [index as f32 / count as f32, 0., 1. / count as f32, 1.]).collect()
}

/// The panes from the top to the bottom, and from the left to the right.
pub(super) fn order(areas: &[Area]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..areas.len()).collect();
    order.sort_by(|&a, &b| {
        let key = |index: usize| (areas[index][1], areas[index][0]);
        let (a, b) = (key(a), key(b));
        if same(a.0, b.0) { a.1.total_cmp(&b.1) } else { a.0.total_cmp(&b.0) }
    });
    order
}

/// A line between panes that can be moved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Line {
    /// It stands between a left and a right side.
    pub upright: bool,
    pub at: f32,
    pub from: f32,
    pub to: f32,
}

pub(super) fn lines(areas: &[Area]) -> Vec<Line> {
    let mut found: Vec<Line> = Vec::new();
    for axis in [0, 1] {
        let across = 1 - axis;
        let mut parts: Vec<Line> = Vec::new();
        for a in areas {
            for b in areas {
                let (from, to) = (a[across].max(b[across]), end(a, across).min(end(b, across)));
                if same(end(a, axis), b[axis]) && to - from > NEAR {
                    // All of both panes, so that a line moves every pane that touches it.
                    let (from, to) = (a[across].min(b[across]), end(a, across).max(end(b, across)));
                    parts.push(Line { upright: axis == 0, at: b[axis], from, to });
                }
            }
        }
        parts.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.from.total_cmp(&b.from)));
        for part in parts {
            match found.last_mut().filter(|line| line.upright == part.upright && same(line.at, part.at) && part.from < line.to - NEAR) {
                Some(line) => line.to = line.to.max(part.to),
                None => found.push(part),
            }
        }
    }
    found
}

/// Moves a line as far as the panes beside it allow.
pub(super) fn slide(areas: &[Area], line: Line, to: f32) -> Vec<Area> {
    let axis = usize::from(!line.upright);
    let across = 1 - axis;
    let along = |area: &Area| area[across] > line.from - NEAR && end(area, across) < line.to + NEAR;
    let before = |area: &Area| along(area) && same(end(area, axis), line.at);
    let after = |area: &Area| along(area) && same(area[axis], line.at);
    let least = areas.iter().filter(|area| before(area)).map(|area| area[axis] + SMALLEST).fold(0., f32::max);
    let most = areas.iter().filter(|area| after(area)).map(|area| end(area, axis) - SMALLEST).fold(1., f32::min);
    if !to.is_finite() || least > most {
        return areas.to_vec();
    }
    let to = to.clamp(least, most);
    areas
        .iter()
        .map(|area| {
            let mut next = *area;
            if before(area) {
                next[axis + 2] = to - area[axis];
            } else if after(area) {
                next[axis + 2] = end(area, axis) - to;
                next[axis] = to;
            }
            next
        })
        .collect()
}

/// Whether saved areas fill the room without a gap and without lying over each other.
pub(super) fn sound(areas: &[Area]) -> bool {
    let inside = |area: &Area| {
        area.iter().all(|part| part.is_finite() && *part > -NEAR) && area[2] >= SMALLEST / 2. && area[3] >= SMALLEST / 2.
            && end(area, 0) < 1. + NEAR && end(area, 1) < 1. + NEAR
    };
    let apart = |a: &Area, b: &Area| [0, 1].into_iter().any(|axis| end(a, axis) < b[axis] + NEAR || end(b, axis) < a[axis] + NEAR);
    let filled: f32 = areas.iter().map(|area| area[2] * area[3]).sum();
    areas.iter().all(inside)
        && (filled - 1.).abs() < 0.01
        && areas.iter().enumerate().all(|(index, area)| areas[index + 1..].iter().all(|other| apart(area, other)))
}

/// The buttons in the middle of a pane, in pixels.
pub(super) const GUIDE: f32 = 38.;
pub(super) const GUIDE_STEP: f32 = 44.;
/// This close to the outer side, the whole side is meant.
const RIM: f32 = 18.;

/// What the pointer means at this place. Between the buttons and the edges it means nothing, so a tab can be let go there.
pub(super) fn aim(areas: &[Area], width: f32, height: f32, x: f32, y: f32) -> Option<Aim> {
    if x < 0. || y < 0. || x > width || y > height {
        return None;
    }
    if areas.len() > 1 {
        let rim = [(x, Side::Left), (width - x, Side::Right), (y, Side::Top), (height - y, Side::Bottom)];
        let (distance, side) = rim.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
        if distance < RIM {
            return Some(Aim::Along(side));
        }
    }
    let at = areas.iter().position(|area| {
        x >= area[0] * width && x <= end(area, 0) * width && y >= area[1] * height && y <= end(area, 1) * height
    })?;
    let area = areas[at];
    let (wide, high) = (area[2] * width, area[3] * height);
    let (left, top) = (x - area[0] * width, y - area[1] * height);
    let (from_middle, below_middle) = (left - wide / 2., top - high / 2.);
    let on = |column: f32, row: f32| {
        (from_middle - column * GUIDE_STEP).abs() <= GUIDE / 2. && (below_middle - row * GUIDE_STEP).abs() <= GUIDE / 2.
    };
    if on(0., 0.) {
        return (areas.len() > 1).then_some(Aim::Into(at));
    }
    for (side, column, row) in [(Side::Left, -1., 0.), (Side::Right, 1., 0.), (Side::Top, 0., -1.), (Side::Bottom, 0., 1.)] {
        if on(column, row) {
            return Some(Aim::Beside(at, side));
        }
    }
    let near = [(left / wide, Side::Left), (1. - left / wide, Side::Right), (top / high, Side::Top), (1. - top / high, Side::Bottom)];
    let (distance, side) = near.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
    (distance < 0.2).then_some(Aim::Beside(at, side))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_dock_on_every_side_and_the_room_stays_filled() {
        // Every way to dock up to four panes, and to close any of them again.
        let mut layouts = vec![vec![WHOLE]];
        for _ in 0..3 {
            let mut next = Vec::new();
            for areas in &layouts {
                for side in Side::ALL {
                    next.extend(cut(areas, Aim::Along(side)));
                    next.extend((0..areas.len()).filter_map(|at| cut(areas, Aim::Beside(at, side))));
                }
            }
            for areas in &next {
                assert!(sound(areas), "{areas:?}");
                for at in 0..areas.len() {
                    let left = close(areas, at);
                    assert_eq!(left.len(), areas.len() - 1);
                    assert!(sound(&left), "{areas:?} without {at} is {left:?}");
                }
                for line in lines(areas) {
                    for to in [0., 0.3, 0.8, 1., f32::NAN] {
                        assert!(sound(&slide(areas, line, to)), "{areas:?} {line:?} to {to}");
                    }
                }
            }
            layouts = next;
        }
        assert!(!sound(&[[0., 0., 0.5, 1.]]) && !sound(&[WHOLE, WHOLE]) && !sound(&[]));
    }

    #[test]
    fn a_line_moves_the_panes_on_both_sides() {
        let three = [[0., 0., 0.5, 1.], [0.5, 0., 0.5, 0.5], [0.5, 0.5, 0.5, 0.5]];
        let found = lines(&three);
        assert_eq!(found, [Line { upright: true, at: 0.5, from: 0., to: 1. }, Line { upright: false, at: 0.5, from: 0.5, to: 1. }]);
        assert_eq!(slide(&three, found[0], 0.75), [[0., 0., 0.75, 1.], [0.75, 0., 0.25, 0.5], [0.75, 0.5, 0.25, 0.5]]);
        assert_eq!(slide(&three, found[1], 0.25)[0], three[0], "Only what touches the line moves");
        assert!((slide(&three, found[0], 0.)[0][2] - SMALLEST).abs() < 0.001);
    }

    #[test]
    fn panes_are_counted_as_they_are_read() {
        assert_eq!(order(&[[0.5, 0., 0.5, 1.], [0., 0.5, 0.5, 0.5], [0., 0., 0.5, 0.5]]), [2, 0, 1]);
    }

    #[test]
    fn the_pointer_means_the_button_or_the_edge_below_it() {
        let two = [[0., 0., 0.5, 1.], [0.5, 0., 0.5, 1.]];
        let at = |x, y| aim(&two, 1000., 600., x, y);
        assert_eq!(at(250., 300.), Some(Aim::Into(0)));
        assert_eq!(at(750. + GUIDE_STEP, 300.), Some(Aim::Beside(1, Side::Right)));
        assert_eq!(at(750., 300. - GUIDE_STEP), Some(Aim::Beside(1, Side::Top)));
        assert_eq!(at(470., 200.), Some(Aim::Beside(0, Side::Right)));
        assert_eq!(at(990., 200.), Some(Aim::Along(Side::Right)));
        assert_eq!(at(250., 595.), Some(Aim::Along(Side::Bottom)));
        assert_eq!(at(250., 200.), None, "There is room to let go");
        assert_eq!(at(-5., 200.), None);
        // One pane has its tabs at the top of the window.
        assert_eq!(aim(&[WHOLE], 1000., 600., 500., 300.), None);
        assert_eq!(aim(&[WHOLE], 1000., 600., 5., 300.), Some(Aim::Beside(0, Side::Left)));
    }
}
