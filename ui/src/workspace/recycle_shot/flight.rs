//! How the paper ball flies. The court is 400 by 225 units with its origin at the top left.
//!
//! Time passes in fixed steps, so a throw ends the same way at every frame rate.

pub(super) const WIDTH: f32 = 400.;
pub(super) const FLOOR: f32 = 190.;
/// The height of the bin's mouth.
pub(super) const MOUTH: f32 = 126.;
/// From the middle of the bin to each of its sides.
pub(super) const HALF: f32 = 25.;
pub(super) const RADIUS: f32 = 9.;
/// Where the ball waits.
pub(super) const START: (f32, f32) = (110., FLOOR - RADIUS);

const RIM: f32 = 2.;
const STEP: f32 = 1. / 240.;
const GRAVITY: f32 = 900.;
/// The share of the speed that the air takes in a second.
const DRAG: f32 = 0.25;
const FASTEST: f32 = 760.;
/// A slower swipe is a slip of the hand.
const SLOWEST: f32 = 180.;
/// A throw with the slider or the keyboard always goes this fast upward.
const LOB: f32 = 545.;
/// Nobody waits longer than this for a ball that balances on the rim.
const PATIENCE: f32 = 5.;
/// The ball stays in the bin for a moment before anything happens.
const HOLD: f32 = 0.9;
/// The hand pulls the ball back no further than this.
pub(super) const PULL: f32 = 70.;
/// The guide shows this share of the way to the first thing in it. The rest is up to the player.
const SHOWN: f32 = 0.68;
/// A window that hung does not fast-forward the ball.
const CATCH_UP: f32 = 0.1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum End {
    Scored,
    Missed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Touch {
    Rim,
    Wall,
    Floor,
    Entry,
}

/// What happened since the last frame.
#[derive(Debug, Default)]
pub(super) struct Frame {
    /// Only touches that can be heard.
    pub touches: Vec<Touch>,
    /// Told once.
    pub end: Option<End>,
}

#[derive(Clone, Debug)]
pub(super) struct Flight {
    pub at: (f32, f32),
    /// Degrees.
    pub turn: f32,
    speed: (f32, f32),
    bin: f32,
    spare: f32,
    pub age: f32,
    entered: Option<f32>,
    ended: bool,
    /// How far the bin leans and how fast that changes, in degrees.
    pub sway: f32,
    swing: f32,
    /// It touched something before it dropped in.
    pub touched: bool,
}

/// Where an aim or a target from 0 to 100 is on the court.
pub(super) fn place(aim: f32) -> f32 {
    30. + aim.clamp(0., 100.) * 3.4
}

/// The aim that comes down at this place.
pub(super) fn aim(x: f32) -> f32 {
    ((x - 30.) / 3.4).clamp(0., 100.)
}

impl Flight {
    fn new(speed: (f32, f32), target: i32) -> Self {
        Self { at: START, turn: 0., speed, bin: place(target as f32), spare: 0., age: 0., entered: None, ended: false, sway: 0., swing: 0., touched: false }
    }

    /// The slider and the keyboard choose where the ball comes down at the height of the mouth.
    pub(super) fn aimed(aim: f32, target: i32) -> Self {
        // The way sideways grows evenly with the speed, so one try flight tells how far one unit goes.
        let (mut height, mut up, mut way, mut share) = (START.1, -LOB, 0., 1.);
        while up < 0. || height < MOUTH {
            up = (up + GRAVITY * STEP) * (1. - DRAG * STEP);
            share *= 1. - DRAG * STEP;
            height += up * STEP;
            way += share * STEP;
        }
        Self::new(((place(aim) - START.0) / way, -LOB), target)
    }

    /// Nothing flies when the swipe was not a clear one upward.
    pub(super) fn swiped(speed: (f32, f32), target: i32) -> Option<Self> {
        let size = speed.0.hypot(speed.1);
        if !size.is_finite() || speed.1 > -SLOWEST {
            return None;
        }
        let share = (FASTEST / size).min(1.);
        Some(Self::new((speed.0 * share, speed.1 * share), target))
    }

    /// The ball was pulled back by this much and let go, like from a slingshot.
    pub(super) fn pulled(by: (f32, f32), target: i32) -> Option<Self> {
        let share = FASTEST / PULL;
        Self::swiped((-by.0 * share, -by.1 * share), target)
    }

    /// Whether this throw will score.
    pub(super) fn scores(&self) -> bool {
        let mut ball = self.clone();
        loop {
            if let Some(end) = ball.advance(CATCH_UP).end {
                return end == End::Scored;
            }
        }
    }

    /// The first part of the way, for the dots that show it.
    pub(super) fn guide(&self) -> Vec<(f32, f32)> {
        let (mut ball, mut frame, mut way) = (self.clone(), Frame::default(), Vec::new());
        for step in 1.. {
            ball.step(&mut frame);
            if ball.touched || ball.entered.is_some() || ball.ended {
                break;
            }
            if step % 12 == 0 {
                way.push(ball.at);
            }
        }
        way.truncate((way.len() as f32 * SHOWN) as usize);
        way
    }

    pub(super) fn inside(&self) -> bool {
        self.entered.is_some()
    }

    pub(super) fn advance(&mut self, seconds: f32) -> Frame {
        let mut frame = Frame::default();
        if !seconds.is_finite() || seconds <= 0. {
            return frame;
        }
        self.spare += seconds.min(CATCH_UP);
        while self.spare >= STEP && !self.ended {
            self.spare -= STEP;
            self.step(&mut frame);
        }
        frame
    }

    fn step(&mut self, frame: &mut Frame) {
        self.age += STEP;
        // The bin rocks like a spring and calms down.
        self.swing += (-420. * self.sway - 9. * self.swing) * STEP;
        self.sway += self.swing * STEP;
        let before = self.at.1;
        self.speed.1 += GRAVITY * STEP;
        self.speed.0 *= 1. - DRAG * STEP;
        self.speed.1 *= 1. - DRAG * STEP;
        self.at.0 += self.speed.0 * STEP;
        self.at.1 += self.speed.1 * STEP;
        self.turn = (self.turn + self.speed.0 * STEP / RADIUS * 57.3) % 360.;

        if self.at.1 > FLOOR - RADIUS {
            self.at.1 = FLOOR - RADIUS;
            self.bounce((0., -1.), Touch::Floor, frame);
        }
        if self.at.0 < RADIUS {
            self.at.0 = RADIUS;
            self.bounce((1., 0.), Touch::Wall, frame);
        } else if self.at.0 > WIDTH - RADIUS {
            self.at.0 = WIDTH - RADIUS;
            self.bounce((-1., 0.), Touch::Wall, frame);
        }
        for side in [self.bin - HALF, self.bin + HALF] {
            // Each side of the bin is a thin upright bar with a round top.
            let near = self.at.1.clamp(MOUTH, FLOOR);
            let (x, y) = (self.at.0 - side, self.at.1 - near);
            let far = x.hypot(y);
            if far > 0. && far < RADIUS + RIM {
                let away = (x / far, y / far);
                self.at = (side + away.0 * (RADIUS + RIM), near + away.1 * (RADIUS + RIM));
                let push = (self.speed.0 * away.0 + self.speed.1 * away.1).min(0.) * away.0;
                self.swing = (self.swing + push * 0.5).clamp(-130., 130.);
                self.bounce(away, if near == MOUTH { Touch::Rim } else { Touch::Wall }, frame);
            }
        }

        // In through the mouth from above, and then really inside.
        let between = (self.at.0 - self.bin).abs() < HALF;
        if self.entered.is_none() && between && self.speed.1 > 0. && before <= MOUTH + RADIUS && self.at.1 > MOUTH + RADIUS {
            self.entered = Some(self.age);
            self.swing = (self.swing + self.speed.0.signum() * 45.).clamp(-130., 130.);
            frame.touches.push(Touch::Entry);
        }
        let resting = self.at.1 >= FLOOR - RADIUS - 0.1 && self.speed.0.hypot(self.speed.1) < 14.;
        self.ended = match self.entered {
            Some(since) => self.age - since >= HOLD,
            None => resting || self.age >= PATIENCE,
        };
        if self.ended {
            frame.end = Some(if self.entered.is_some() { End::Scored } else { End::Missed });
        }
    }

    /// Paper gives most of its speed away.
    fn bounce(&mut self, away: (f32, f32), touch: Touch, frame: &mut Frame) {
        let into = self.speed.0 * away.0 + self.speed.1 * away.1;
        if into >= 0. {
            return;
        }
        self.touched |= self.entered.is_none();
        let back = if into < -40. { 1.42 } else { 1. };
        self.speed.0 -= into * back * away.0;
        self.speed.1 -= into * back * away.1;
        if touch == Touch::Floor {
            self.speed.0 *= if into < -40. { 0.8 } else { 0.97 };
        }
        if into < -70. && self.entered.is_none() {
            frame.touches.push(touch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGETS: [i32; 4] = [56, 65, 74, 83];

    /// Follows a throw to its end with this much time between two frames.
    fn play(mut flight: Flight, frames: impl Iterator<Item = f32>) -> (End, Vec<Touch>, Flight) {
        let (mut touches, mut end) = (Vec::new(), None);
        for seconds in frames.take(4000) {
            let frame = flight.advance(seconds);
            touches.extend(frame.touches);
            if let Some(what) = frame.end {
                assert!(end.replace(what).is_none(), "A throw ends once");
            }
        }
        (end.expect("A throw ends"), touches, flight)
    }

    fn at(rate: f32) -> impl Iterator<Item = f32> {
        std::iter::repeat(1. / rate)
    }

    #[test]
    fn a_throw_at_the_target_scores_and_one_beside_it_misses() {
        for target in TARGETS {
            for off in [-3., 0., 3.] {
                assert_eq!(play(Flight::aimed(target as f32 + off, target), at(60.)).0, End::Scored, "{target} {off}");
            }
            for aim in [0., target as f32 - 14., target as f32 + 14.] {
                assert_eq!(play(Flight::aimed(aim, target), at(60.)).0, End::Missed, "{target} {aim}");
            }
        }
    }

    #[test]
    fn a_throw_ends_the_same_way_at_every_frame_rate() {
        for target in TARGETS {
            for aim in 0..=100 {
                let throw = Flight::aimed(aim as f32, target);
                let usual = play(throw.clone(), at(60.));
                let uneven = [0.004, 0.031, 0.0, 0.017, 0.09].into_iter().cycle();
                for other in [play(throw.clone(), at(30.)), play(throw.clone(), at(120.)), play(throw, uneven)] {
                    assert_eq!((other.0, &other.1), (usual.0, &usual.1), "{target} {aim}");
                    assert!((other.2.at.0 - usual.2.at.0).abs() < 0.01 && (other.2.at.1 - usual.2.at.1).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn the_rim_turns_a_ball_away_and_the_floor_and_wall_stop_it() {
        let mut rims = 0;
        for target in TARGETS {
            for aim in 0..=100 {
                let (end, touches, ball) = play(Flight::aimed(aim as f32, target), at(60.));
                rims += usize::from(end == End::Missed && touches.contains(&Touch::Rim));
                assert_eq!(touches.contains(&Touch::Entry), end == End::Scored);
                assert!(ball.at.0 >= RADIUS && ball.at.0 <= WIDTH - RADIUS && ball.at.1 <= FLOOR - RADIUS + 0.01, "{ball:?}");
            }
        }
        assert!(rims > 0, "Some throws bounce off the rim and miss");
        let (end, touches, _) = play(Flight::swiped((-760., -400.), 56).unwrap(), at(60.));
        assert_eq!(end, End::Missed);
        assert!(touches.contains(&Touch::Wall) && touches.contains(&Touch::Floor));
        assert!(touches.len() < 12, "A ball that comes to rest is quiet: {touches:?}");
    }

    #[test]
    fn a_ball_that_rolls_against_the_bin_never_gets_inside() {
        for speed in [(700., -190.), (500., -181.), (300., -200.)] {
            assert_eq!(play(Flight::swiped(speed, 56).unwrap(), at(60.)).0, End::Missed, "{speed:?}");
        }
    }

    #[test]
    fn only_a_clear_swipe_upward_throws() {
        for slip in [(0., 0.), (0., -60.), (600., -20.), (100., 500.), (f32::NAN, -400.), (0., f32::NEG_INFINITY)] {
            assert!(Flight::swiped(slip, 65).is_none(), "{slip:?}");
        }
        let fast = Flight::swiped((9000., -90000.), 65).unwrap();
        assert!(fast.speed.0.hypot(fast.speed.1) <= FASTEST + 0.1);
        assert!((-1000..=1000).any(|x| play(Flight::swiped((x as f32, -560.), 65).unwrap(), at(60.)).0 == End::Scored));
    }

    #[test]
    fn a_pull_throws_the_other_way_and_the_guide_tells_the_truth() {
        assert!(Flight::pulled((0., 0.), 65).is_none() && Flight::pulled((0., -40.), 65).is_none());
        for target in TARGETS {
            let pulls = (-70..=0).flat_map(|x| (17..=70).map(move |y| (x as f32, y as f32))).filter(|pull| pull.0.hypot(pull.1) <= PULL);
            let mut hits = 0;
            for pull in pulls.step_by(7) {
                let throw = Flight::pulled(pull, target).unwrap();
                let scores = throw.scores();
                hits += usize::from(scores);
                assert_eq!(play(throw.clone(), at(60.)).0 == End::Scored, scores, "{target} {pull:?}");
                let guide = throw.guide();
                assert!(guide.len() < 40 && guide.iter().all(|dot| dot.1 < FLOOR && dot.0 > START.0 - 1.), "{guide:?}");
            }
            assert!(hits > 3, "{hits} pulls hit {target}");
        }
    }

    #[test]
    fn the_bin_rocks_when_it_is_hit_and_calms_down() {
        let mut most = 0f32;
        for aim in 0..=100 {
            let mut ball = Flight::aimed(aim as f32, 65);
            loop {
                let frame = ball.advance(1. / 60.);
                most = most.max(ball.sway.abs());
                if frame.end.is_some() {
                    break;
                }
            }
            assert!(ball.sway.is_finite());
        }
        assert!((1.5..12.).contains(&most), "{most} degrees");
    }

    #[test]
    fn a_window_that_hung_does_not_finish_the_throw_unseen() {
        let mut flight = Flight::aimed(65., 65);
        assert!(flight.advance(30.).end.is_none());
        assert!(flight.age <= CATCH_UP + STEP);
        for odd in [-1., f32::NAN] {
            assert!(flight.advance(odd).end.is_none());
        }
        assert!(flight.at.0.is_finite() && flight.at.1.is_finite());
    }
}
