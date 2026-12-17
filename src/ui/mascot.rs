//! The mouse beside the history. It smokes, and when the cigarette is
//! finished it leaves to fetch a new pack. Everything is drawn from one
//! picture; what moves is computed from the time alone.

use super::screen::{fit, span, width, Ink, Row};
use std::sync::OnceLock;
use std::time::Instant;

/// Braille characters with a color for each, as terminals print them.
const ART: &str = include_str!("../../assets/mascot.ans");

/// Seconds a cigarette lasts, the mouse takes to walk and stays away.
const BURN: f32 = 240.0;
const WALK: f32 = 3.0;
const AWAY: f32 = 8.0;

/// Where the cigarette leaves the mouth and where a new one ends, in dots of
/// the picture.
const MOUTH: (f32, f32) = (138.0, 121.0);
const TIP: (f32, f32) = (164.0, 127.0);
/// The part of the picture that shows the cigarette as it was drawn.
const DRAWN: (std::ops::Range<usize>, std::ops::Range<usize>) = (138..158, 118..130);

const PAPER: Rgb = [244, 240, 228];
const EMBER: [Rgb; 2] = [[255, 70, 30], [255, 150, 40]];
const HAZE: Rgb = [228, 228, 228];
const DISC: Rgb = [214, 150, 72];
const HOT: Rgb = [255, 236, 150];
const ASH: Rgb = [176, 176, 176];
const FUR: Rgb = [128, 117, 108];
const EYE: Rgb = [246, 243, 226];
const SHADE: Rgb = [104, 36, 10];
const SHINE: Rgb = [255, 244, 200];
const PRINT: Rgb = [150, 96, 44];

/// Where a mark appears above the head, in dots of the picture.
const ABOVE: (usize, usize) = (84, 28);
/// Marks of five dots a line, drawn three times the size.
const SURPRISE: [u8; 7] = [
    0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
];
const SPARKLE: [[u8; 7]; 2] = [
    [
        0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000,
    ],
    [
        0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b00000,
    ],
];

/// Parts of the picture as left, top, right and bottom, in dots: the eyes
/// below their lids, the ear that twitches and the space the tail moves in.
type Part = (usize, usize, usize, usize);
const EYES: [Part; 2] = [(95, 98, 112, 104), (120, 97, 134, 103)];
const EAR: Part = (112, 26, 150, 88);
const TAIL: Part = (12, 176, 92, 238);

/// Seconds between two deep draws on the cigarette, and when in that time
/// one begins.
const DRAW_EVERY: f32 = 20.0;
const DRAW_AT: f32 = 14.0;
const DRAW: f32 = 1.2;

/// Position of each bit of a braille character in its cell.
const BITS: [(usize, usize); 8] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (1, 0),
    (1, 1),
    (1, 2),
    (0, 3),
    (1, 3),
];

type Rgb = [u8; 3];

#[derive(Clone, Copy, Default)]
struct Dot {
    on: bool,
    rgb: Rgb,
    /// Drawn over the picture, so it must survive shrinking.
    top: bool,
}

struct Picture {
    width: usize,
    height: usize,
    dots: Vec<Dot>,
    /// The part that is not empty: left, top, width and height.
    area: (usize, usize, usize, usize),
}

fn picture() -> &'static Picture {
    static PICTURE: OnceLock<Picture> = OnceLock::new();
    PICTURE.get_or_init(|| parse(ART))
}

fn parse(art: &str) -> Picture {
    let mut cells: Vec<Vec<(u32, Rgb)>> = Vec::new();
    for line in art.lines() {
        let mut row = Vec::new();
        let mut rgb = [0; 3];
        let mut rest = line;
        while let Some(c) = rest.chars().next() {
            if let Some(code) = rest.strip_prefix("\x1b[") {
                let (code, after) = code.split_once('m').unwrap_or((code, ""));
                let mut numbers = code.split(';').map(|n| n.parse().unwrap_or(0));
                if (numbers.next(), numbers.next()) == (Some(38), Some(2)) {
                    rgb = [0; 3].map(|_| numbers.next().unwrap_or(0));
                }
                rest = after;
                continue;
            }
            let bits = (c as u32).wrapping_sub(0x2800);
            row.push((if bits < 256 { bits } else { 0 }, rgb));
            rest = &rest[c.len_utf8()..];
        }
        cells.push(row);
    }
    // Empty cells are black ones in the picture.
    let dark = |rgb: &Rgb| rgb.iter().map(|c| u32::from(*c)).sum::<u32>() < 30;
    let columns = cells.iter().map(Vec::len).max().unwrap_or(0);
    let (width, height) = (columns * 2, cells.len() * 4);
    let mut dots = vec![Dot::default(); width * height];
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for (y, row) in cells.iter().enumerate() {
        for (x, (bits, rgb)) in row.iter().enumerate() {
            if *bits == 0 || dark(rgb) {
                continue;
            }
            (left, right) = (left.min(x * 2), right.max(x * 2 + 2));
            (top, bottom) = (top.min(y * 4), bottom.max(y * 4 + 4));
            for (bit, (dx, dy)) in BITS.iter().enumerate() {
                if bits >> bit & 1 == 1 {
                    let dot = &mut dots[(y * 4 + dy) * width + x * 2 + dx];
                    (dot.on, dot.rgb) = (true, *rgb);
                }
            }
        }
    }
    let area = (
        left.min(right),
        top.min(bottom),
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    );
    Picture {
        width,
        height,
        dots,
        area,
    }
}

/// What the mouse is doing, with the seconds or the share of it that passed.
#[derive(Debug, PartialEq)]
enum Scene {
    Smoking(f32),
    Leaving(f32),
    Away,
    Returning(f32),
}

/// The scene at a time and the number of the pack that is being smoked.
fn scene(seconds: f32) -> (Scene, usize) {
    let round = BURN + WALK + AWAY + WALK;
    let pack = (seconds / round) as usize + 1;
    let now = seconds % round;
    let scene = if now < BURN {
        Scene::Smoking(now)
    } else if now < BURN + WALK {
        Scene::Leaving((now - BURN) / WALK)
    } else if now < BURN + WALK + AWAY {
        Scene::Away
    } else {
        Scene::Returning((now - BURN - WALK - AWAY) / WALK)
    };
    (scene, pack)
}

/// A look the mouse puts on for a moment because of what happened.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mood {
    /// One eye wide open, the other closed.
    Wink,
    /// Both eyes wide open.
    Startled,
}

/// Whether a moment lies in a span of some length that begins at one of the
/// given seconds of every round.
fn during(seconds: f32, round: f32, starts: &[f32], length: f32) -> bool {
    let now = seconds % round;
    starts
        .iter()
        .any(|start| now >= *start && now < start + length)
}

fn mix(a: Rgb, b: Rgb, share: f32) -> Rgb {
    let share = share.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| (f32::from(a[i]) * (1.0 - share) + f32::from(b[i]) * share) as u8)
}

impl Picture {
    fn dot(&self, dots: &[Dot], x: isize, y: isize) -> Dot {
        let inside = x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height;
        if inside {
            dots[y as usize * self.width + x as usize]
        } else {
            Dot::default()
        }
    }

    /// The picture with everything that moves by itself: the eyes blink, an
    /// ear twitches and the tail swings. Now and then it winks or opens an
    /// eye to look at the work, unless a mood says what the eyes do.
    /// While work is going on it looks over far more often.
    fn posed(&self, seconds: f32, mood: Option<Mood>, watching: bool) -> Vec<Dot> {
        let mut dots = self.dots.clone();
        let blink = during(seconds, 23.0, &[2.0, 6.5, 9.1, 15.0, 19.4], 0.2);
        let wink = during(seconds, 31.0, &[12.0], 0.9).then_some(Mood::Wink);
        let peek =
            during(seconds, 37.0, &[20.0], 1.5) || (watching && during(seconds, 9.0, &[3.0], 3.0));
        match mood.or(wink) {
            Some(Mood::Wink) => {
                self.open(&mut dots, EYES[0]);
                self.close(&mut dots, EYES[1]);
            }
            Some(Mood::Startled) => EYES.into_iter().for_each(|eye| self.open(&mut dots, eye)),
            None if blink => EYES.into_iter().for_each(|eye| self.close(&mut dots, eye)),
            None if peek => self.open(&mut dots, EYES[0]),
            None => {}
        }
        if during(seconds, 17.0, &[5.0, 5.4], 0.2) {
            self.lean(&mut dots, EAR, 2);
        }
        self.swing(&mut dots, TAIL, (seconds * 2.0).sin() * 2.5);
        // What it feels stands above its head.
        match mood {
            Some(Mood::Startled) => self.stamp(&mut dots, ABOVE, &SURPRISE, EMBER[0]),
            Some(Mood::Wink) => {
                let turn = (seconds * 4.0) as usize % 2;
                self.stamp(&mut dots, ABOVE, &SPARKLE[turn], HOT);
            }
            None => {}
        }
        dots
    }

    /// Draws a mark over the picture, three dots for each of its own.
    fn stamp(&self, dots: &mut [Dot], at: (usize, usize), mark: &[u8; 7], rgb: Rgb) {
        for (line, bits) in mark.iter().enumerate() {
            for column in (0..5).filter(|column| bits >> (4 - column) & 1 == 1) {
                for (dx, dy) in (0..9).map(|i| (i % 3, i / 3)) {
                    self.put(dots, at.0 + column * 3 + dx, at.1 + line * 3 + dy, rgb);
                }
            }
        }
    }

    /// One dot over the picture, if it lies inside.
    fn put(&self, dots: &mut [Dot], x: usize, y: usize, rgb: Rgb) {
        if x < self.width && y < self.height {
            dots[y * self.width + x] = Dot {
                on: true,
                rgb,
                top: true,
            };
        }
    }

    /// Sparks that fly off the glow on a deep draw.
    fn add_sparks(&self, dots: &mut [Dot], from: (f32, f32), since: f32) {
        for spark in 0..4 {
            let age = (since * 2.5 + spark as f32 * 0.25) % 1.0;
            let x = from.0 + 1.0 + age * (3.0 + spark as f32 * 2.0);
            let y = from.1 - age * (9.0 - spark as f32 * 3.0) + age * age * 8.0;
            if y >= 0.0 {
                self.put(dots, x as usize, y as usize, mix(HOT, EMBER[0], age));
            }
        }
    }

    /// The place without the mouse: the butt it left on the ground, still
    /// smoking, and its footprints to the right.
    fn left_behind(&self, seconds: f32) -> Vec<Dot> {
        let mut dots = vec![Dot::default(); self.dots.len()];
        let (left, top, wide, high) = self.area;
        let ground = top + high.saturating_sub(14);
        let butt = left + wide / 2;
        for x in 0..7 {
            let rgb = if x < 2 { EMBER[1] } else { PAPER };
            let rgb = if x == 6 { ASH } else { rgb };
            self.put(&mut dots, butt + x, ground, rgb);
            self.put(&mut dots, butt + x, ground + 1, rgb);
        }
        // A thin thread of smoke that sways and thins out.
        for up in (2..60).filter(|up| up % 2 == 0) {
            let sway = ((up as f32) * 0.2 + seconds * 1.5).sin() * (up as f32 / 14.0);
            let x = (butt + 7) as f32 + sway;
            self.put(
                &mut dots,
                x as usize,
                ground - up,
                mix(HAZE, [40, 40, 40], up as f32 / 60.0),
            );
        }
        let mut x = butt + 18;
        let mut step = 0;
        while x + 4 < left + wide {
            let y = ground + 3 + step % 2 * 4;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1), (3, 0)] {
                self.put(&mut dots, x + dx, y + dy, PRINT);
            }
            (x, step) = (x + 9, step + 1);
        }
        dots
    }

    /// Covers an eye with the fur above it. Its last line stays dark, as
    /// the lashes.
    fn close(&self, dots: &mut [Dot], (left, top, right, bottom): Part) {
        for y in top..bottom {
            for x in left..right {
                let above = self.dot(&self.dots, x as isize, top as isize - 6);
                let rgb = if above.on { above.rgb } else { FUR };
                let on = y + 1 < bottom;
                dots[y * self.width + x] = Dot {
                    on,
                    rgb,
                    top: false,
                };
            }
        }
    }

    /// Draws an eye wide open over a half-closed one. It looks to the left,
    /// where the work is.
    fn open(&self, dots: &mut [Dot], (left, top, right, bottom): Part) {
        let (wide, high) = ((right - left) as f32 / 2.0 + 0.5, 7.0);
        let (middle, lid) = (left as f32 + wide - 0.5, top as f32 - 2.0);
        for y in top.saturating_sub(10)..bottom + 1 {
            for x in left.saturating_sub(1)..right + 1 {
                let (dx, dy) = ((x as f32 - middle) / wide, (y as f32 - lid) / high);
                let from_middle = (dx * dx + dy * dy).sqrt();
                let (px, py) = (x as f32 - middle + 2.5, y as f32 - lid - 0.5);
                let pupil = (px * px + py * py).sqrt() < 2.6;
                if from_middle < 1.0 && x < self.width && y < self.height {
                    // A dark rim and a dark pupil in the white.
                    dots[y * self.width + x] = Dot {
                        on: from_middle < 0.8 && !pupil,
                        rgb: EYE,
                        top: false,
                    };
                }
            }
        }
    }

    /// Tilts a part to the right, the more the higher up.
    fn lean(&self, dots: &mut [Dot], (left, top, right, bottom): Part, by: usize) {
        for y in top..bottom {
            let shift = by * (bottom - y) / (bottom - top);
            for x in left + shift..right {
                dots[y * self.width + x] = self.dots[y * self.width + x - shift];
            }
        }
    }

    /// Moves the tail up or down, the more the farther from the body. The
    /// tail is all that is pink in its part.
    fn swing(&self, dots: &mut [Dot], (left, top, right, bottom): Part, by: f32) {
        let pink = |dot: &Dot| {
            let [r, g, b] = dot.rgb;
            dot.on && r > 150 && b > 95 && r > g.saturating_add(25)
        };
        let place = |x: usize, y: usize| y * self.width + x;
        let all = (top..bottom).flat_map(|y| (left..right).map(move |x| (x, y)));
        let tail: Vec<(usize, usize)> = all
            .filter(|(x, y)| pink(&self.dots[place(*x, *y)]))
            .collect();
        for (x, y) in &tail {
            dots[place(*x, *y)].on = false;
        }
        for (x, y) in tail {
            let far = (right - x) as f32 / (right - left) as f32;
            let moved = y as isize + (by * far).round() as isize;
            if moved >= 0 && (moved as usize) < self.height {
                dots[place(x, moved as usize)] = self.dots[place(x, y)];
            }
        }
    }

    /// Draws a cigarette of which a share has burnt into the picture and
    /// returns the place of its tip. The glow is longer on a deep draw.
    fn add_cigarette(&self, dots: &mut [Dot], burnt: f32, glow: Rgb, deep: bool) -> (f32, f32) {
        // The drawn cigarette makes way for the background behind it.
        let (columns, lines) = DRAWN;
        for y in lines.start.min(self.height)..lines.end.min(self.height) {
            for x in columns.start.min(self.width)..columns.end.min(self.width) {
                let below = self.dot(&self.dots, x as isize, lines.end as isize + 3);
                let rgb = if below.on { below.rgb } else { DISC };
                dots[y * self.width + x] = Dot {
                    on: true,
                    rgb,
                    top: false,
                };
            }
        }
        let stub = (
            MOUTH.0 + (TIP.0 - MOUTH.0) * 0.2,
            MOUTH.1 + (TIP.1 - MOUTH.1) * 0.2,
        );
        let burnt = burnt.clamp(0.0, 1.0);
        let tip = (
            TIP.0 + (stub.0 - TIP.0) * burnt,
            TIP.1 + (stub.1 - TIP.1) * burnt,
        );
        let steps = (tip.0 - MOUTH.0).max(1.0) as usize;
        let glowing = if deep { 3 } else { 2 };
        for step in 0..=steps {
            let share = step as f32 / steps as f32;
            let x = (MOUTH.0 + (tip.0 - MOUTH.0) * share) as usize;
            let y = (MOUTH.1 + (tip.1 - MOUTH.1) * share) as isize;
            let rgb = if step + glowing > steps { glow } else { PAPER };
            // A dark line above and below sets it off from the background.
            for (dy, on) in [(-1, false), (0, true), (1, true), (2, false)] {
                let y = y + dy;
                if x < self.width && y >= 0 && (y as usize) < self.height {
                    dots[y as usize * self.width + x] = Dot { on, rgb, top: on };
                }
            }
        }
        tip
    }

    /// A bit of ash that has been falling from a place for some seconds.
    fn add_ash(&self, dots: &mut [Dot], from: (f32, f32), falling: f32) {
        let y = from.1 + 3.0 + falling * falling * 22.0;
        for y in [y as usize, y as usize + 1] {
            if (from.0 as usize) < self.width && y < self.height {
                dots[y * self.width + from.0 as usize] = Dot {
                    on: true,
                    rgb: ASH,
                    top: true,
                };
            }
        }
    }

    /// Lightens the picture where smoke rises from a place. After a deep
    /// draw it is `thick`.
    fn add_smoke(&self, dots: &mut [Dot], from: (f32, f32), seconds: f32, thick: bool) {
        let (more, wider) = if thick { (2.0, 1.4) } else { (1.0, 1.0) };
        const PUFFS: usize = 12;
        const LIFE: f32 = 8.0;
        for puff in 0..PUFFS {
            let age = (seconds + puff as f32 * LIFE / PUFFS as f32) % LIFE;
            // Not yet born when the cigarette was lit.
            if age > seconds {
                continue;
            }
            let sway = (age * 1.1 + puff as f32 * 2.4).sin() * (1.0 + age);
            let x = from.0 + 2.0 + age * 1.5 + sway;
            let y = from.1 - 2.0 - age * 13.0;
            let radius = (3.0 + age * 1.6) * wider;
            let reach = radius.ceil() as isize;
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let (px, py) = (x as isize + dx, y as isize + dy);
                    let distance = ((dx * dx + dy * dy) as f32).sqrt();
                    let inside = px >= 0 && py >= 0 && (px as usize) < self.width;
                    if !inside || (py as usize) >= self.height || distance >= radius {
                        continue;
                    }
                    let dot = &mut dots[py as usize * self.width + px as usize];
                    if dot.on && !dot.top {
                        let strength = (1.0 - distance / radius) * (1.0 - age / LIFE);
                        dot.rgb = mix(dot.rgb, HAZE, (strength * 1.6 * more).min(0.9));
                    }
                }
            }
        }
    }

    /// Shrinks the dots to rows of braille characters. `shift` moves the
    /// picture to the right, in columns, and down, in dots of the picture.
    fn render(&self, dots: &[Dot], columns: usize, lines: usize, shift: (f32, f32)) -> Vec<Row> {
        let (left, top, wide, high) = self.area;
        let scale = (wide as f32 / (columns * 2) as f32)
            .max(high as f32 / (lines * 4) as f32)
            .max(0.01);
        // Centered in the space it does not fill.
        let margin_x = ((columns * 2) as f32 * scale - wide as f32) / 2.0;
        let margin_y = ((lines * 4) as f32 * scale - high as f32) / 2.0;
        let sample = |tx: usize, ty: usize| -> Option<(Rgb, bool)> {
            let x0 = (tx as f32 - shift.0 * 2.0) * scale - margin_x;
            let y0 = ty as f32 * scale - margin_y - shift.1;
            let (mut on, mut all, mut tops) = (0u32, 0u32, 0u32);
            let (mut sum, mut top_sum) = ([0u32; 3], [0u32; 3]);
            let span = |from: f32| (from.floor() as isize)..((from + scale).ceil() as isize);
            for y in span(y0) {
                for x in span(x0) {
                    all += 1;
                    let inside = x >= 0 && y >= 0 && x < wide as isize && y < high as isize;
                    let dot = self.dot(dots, x + left as isize, y + top as isize);
                    if !inside || !dot.on {
                        continue;
                    }
                    on += 1;
                    for i in 0..3 {
                        sum[i] += u32::from(dot.rgb[i]);
                    }
                    if dot.top {
                        tops += 1;
                        for i in 0..3 {
                            top_sum[i] += u32::from(dot.rgb[i]);
                        }
                    }
                }
            }
            if tops > 0 {
                Some((top_sum.map(|c| (c / tops) as u8), true))
            } else if on > 0 && on * 2 >= all {
                Some((sum.map(|c| (c / on) as u8), false))
            } else {
                None
            }
        };
        let mut rows = Vec::with_capacity(lines);
        for line in 0..lines {
            let mut row = Row::new();
            let mut last = None;
            for column in 0..columns {
                let (mut bits, mut count, mut top) = (0u32, 0u32, false);
                let mut sum = [0u32; 3];
                for (bit, (dx, dy)) in BITS.iter().enumerate() {
                    let Some((rgb, over)) = sample(column * 2 + dx, line * 4 + dy) else {
                        continue;
                    };
                    // What is drawn over the picture has the cell to itself.
                    if over && !top {
                        (top, bits, count, sum) = (true, 0, 0, [0; 3]);
                    }
                    if over == top {
                        bits |= 1 << bit;
                        count += 1;
                        for i in 0..3 {
                            sum[i] += u32::from(rgb[i]);
                        }
                    }
                }
                let tone = (bits > 0).then(|| sum.map(|c| (c / count.max(1)) as u8));
                let c = char::from_u32(0x2800 + bits).filter(|_| bits > 0);
                // Neighbors of one color share a span; gaps join the one before.
                if row.is_empty() || (tone.is_some() && tone != last) {
                    let mut new = span("", Ink::Cream);
                    new.tone = tone;
                    row.push(new);
                    last = tone;
                }
                if let Some(span) = row.last_mut() {
                    span.text.push(c.unwrap_or(' '));
                }
            }
            rows.push(row);
        }
        rows
    }
}

/// The letters of the name, seven lines of five dots each.
const LETTERS: [[u8; 7]; 6] = [
    [
        0b11111, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
    ],
    [
        0b11111, 0b10000, 0b10000, 0b10111, 0b10001, 0b10001, 0b11111,
    ],
    [
        0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
    ],
    [
        0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
    ],
    [
        0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
    ],
    [
        0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111,
    ],
];
/// Columns of the name in its small size.
const NAME: usize = 6 * 6 - 1;
/// Seconds between two gleams that run over the name, and how long one runs.
const GLEAM_EVERY: f32 = 9.0;
const GLEAM: f32 = 1.4;

/// The name in the blocky letters of the logo, glowing from orange at the
/// top to rust at the bottom. Twice the size and with a shadow if there is
/// room, and nothing if there is none. Now and then a gleam runs over it.
pub fn wordmark(columns: usize, seconds: f32) -> Vec<Row> {
    let scale = match columns / (NAME + 1) {
        0 if columns < NAME => return Vec::new(),
        0 | 1 => 1,
        _ => 2,
    };
    let (wide, high) = (NAME * scale, 7 * scale);
    let lit = |x: usize, y: usize| {
        let (lx, ly) = (x / scale, y / scale);
        x < wide && y < high && lx % 6 < 5 && LETTERS[lx / 6][ly] >> (4 - lx % 6) & 1 == 1
    };
    // The shadow lies one step to the right and below.
    let depth = scale - 1;
    let shaded = |x: usize, y: usize| depth > 0 && x >= depth && y >= depth && lit(x - 1, y - 1);
    let block = |pair| match pair {
        (true, true) => '█',
        (true, false) => '▀',
        (false, true) => '▄',
        (false, false) => ' ',
    };
    let now = seconds % GLEAM_EVERY;
    let gleam = (now < GLEAM).then(|| now / GLEAM * (wide + 16) as f32 - 8.0);
    // Two dots above each other share a character.
    let lines = (high + depth).div_ceil(2);
    let line = |line: usize| {
        let down = (line as f32 / (high.div_ceil(2) - 1) as f32).min(1.0);
        let glow = mix([255, 176, 32], [196, 64, 12], down);
        let mut row = Row::new();
        for x in 0..wide + depth {
            let letter = (lit(x, line * 2), lit(x, line * 2 + 1));
            let (c, tone) = if letter != (false, false) {
                // The gleam leans like the light it comes from.
                let far = gleam.map(|at| (x as f32 + line as f32 - at).abs());
                let shine = far.map_or(0.0, |far| (1.0 - far / 4.0).max(0.0));
                (block(letter), mix(glow, SHINE, shine))
            } else {
                (block((shaded(x, line * 2), shaded(x, line * 2 + 1))), SHADE)
            };
            match row.last_mut() {
                Some(last) if last.tone == Some(tone) || c == ' ' => last.text.push(c),
                _ => {
                    let mut new = span(c, Ink::Orange);
                    new.tone = Some(tone);
                    row.push(new);
                }
            }
        }
        row
    };
    (0..lines).map(line).collect()
}

/// The mouse and its clock.
pub struct Mascot {
    /// The human wants to see it.
    pub on: bool,
    /// It was part of the latest frame, so the screen has to move.
    pub drawn: bool,
    /// Work is going on, which it watches.
    pub watching: bool,
    started: Instant,
    mood: Option<(Mood, Instant)>,
}

impl Mascot {
    pub fn new() -> Self {
        Mascot {
            on: true,
            drawn: false,
            watching: false,
            started: Instant::now(),
            mood: None,
        }
    }

    /// Columns and lines the picture takes in a space, if it stays
    /// recognizable there.
    pub fn size(columns: usize, lines: usize) -> Option<(usize, usize)> {
        let (_, _, wide, high) = picture().area;
        let (wide, high) = (wide as f32 / 2.0, high as f32 / 4.0);
        let scale = (wide / columns as f32).max(high / lines as f32).max(1.0);
        let size = ((wide / scale) as usize, (high / scale) as usize);
        (size.0 >= 22 && size.1 >= 12).then_some(size)
    }

    /// Shows a mood for a moment: a wink for work that went well, wide
    /// eyes for work that failed.
    pub fn feel(&mut self, mood: Mood) {
        self.mood = Some((mood, Instant::now()));
    }

    pub fn rows(&self, columns: usize, lines: usize) -> Vec<Row> {
        let fresh = |(_, since): &(Mood, Instant)| since.elapsed().as_secs_f32() < 1.5;
        let mood = self.mood.filter(fresh).map(|(mood, _)| mood);
        let look = (mood, self.watching);
        rows_at(columns, lines, self.seconds(), look)
    }

    /// Seconds since the first cigarette was lit.
    pub fn seconds(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    /// One line below the picture: the pack and what is left of the
    /// cigarette, as wide as asked.
    pub fn caption(&self, columns: usize) -> Row {
        caption_at(columns, self.seconds())
    }
}

/// Columns of a new cigarette in the caption.
const LENGTH: usize = 10;

fn caption_at(columns: usize, seconds: f32) -> Row {
    let (scene, pack) = scene(seconds);
    let mut row = match scene {
        Scene::Smoking(since) => {
            let left = LENGTH - (since / BURN * (LENGTH - 1) as f32) as usize;
            let glow = [Ink::Red, Ink::Orange][(seconds * 3.0) as usize % 2];
            vec![
                span(format!("Packung {pack}  "), Ink::Tan),
                span("━━", Ink::Copper),
                span("━".repeat(left), Ink::Cream),
                span("╸", glow),
            ]
        }
        Scene::Leaving(_) | Scene::Away => vec![span("Packung leer", Ink::Copper)],
        Scene::Returning(_) => vec![span(format!("Packung {pack}  frisch"), Ink::Green)],
    };
    if row.iter().map(|span| width(&span.text)).sum::<usize>() > columns {
        return vec![span(" ".repeat(columns), Ink::Cream)];
    }
    let free = columns - row.iter().map(|span| width(&span.text)).sum::<usize>();
    row.insert(0, span(" ".repeat(free / 2), Ink::Cream));
    row.push(span(" ".repeat(free - free / 2), Ink::Cream));
    row
}

fn rows_at(columns: usize, lines: usize, seconds: f32, look: (Option<Mood>, bool)) -> Vec<Row> {
    let (mood, watching) = look;
    let picture = picture();
    let (scene, pack) = scene(seconds);
    // Out to the right and back in from there, a little slower at the start.
    let walk = |share: f32| {
        let steps = (share * 8.0) as usize;
        let hop = if steps % 2 == 1 { 3.0 } else { 0.0 };
        (share * share * (columns + 2) as f32, hop)
    };
    match scene {
        Scene::Smoking(since) => {
            let mut dots = picture.posed(seconds, mood, watching);
            let round = since % DRAW_EVERY;
            let deep = during(since, DRAW_EVERY, &[DRAW_AT], DRAW);
            let glow = if deep {
                HOT
            } else {
                EMBER[(seconds * 3.0) as usize % 2]
            };
            let tip = picture.add_cigarette(&mut dots, since / BURN, glow, deep);
            // The ash falls and the smoke thickens once the draw is over.
            let after = round - DRAW_AT - DRAW;
            if (0.0..1.6).contains(&after) {
                picture.add_ash(&mut dots, tip, after);
            }
            picture.add_smoke(&mut dots, tip, since, (0.0..3.5).contains(&after));
            if deep {
                picture.add_sparks(&mut dots, tip, since);
            }
            picture.render(&dots, columns, lines, (0.0, 0.0))
        }
        Scene::Leaving(share) => {
            let mut dots = picture.posed(seconds, mood, false);
            picture.add_cigarette(&mut dots, 1.0, EMBER[0], false);
            picture.render(&dots, columns, lines, walk(share))
        }
        Scene::Returning(share) => {
            let mut dots = picture.posed(seconds, mood, false);
            picture.add_cigarette(&mut dots, 0.0, EMBER[0], false);
            picture.render(&dots, columns, lines, walk(1.0 - share))
        }
        Scene::Away => {
            let dots = picture.left_behind(seconds);
            let mut rows = picture.render(&dots, columns, lines, (0.0, 0.0));
            let text = fit(&format!("holt Packung Nr. {}", pack + 1), columns);
            let pad = " ".repeat((columns - width(&text)) / 2);
            let rest = " ".repeat(columns - width(&text) - width(&pad));
            if let Some(row) = rows.get_mut(lines / 3) {
                *row = vec![
                    span(pad, Ink::Cream),
                    span(text, Ink::Copper),
                    span(rest, Ink::Cream),
                ];
            }
            rows
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::screen::{plain, row_width};
    use super::*;

    #[test]
    fn reads_the_picture() {
        let picture = picture();
        assert_eq!((picture.width, picture.height), (200, 276));
        let (left, top, wide, high) = picture.area;
        assert!(left + wide <= picture.width && top + high <= picture.height);
        assert!(wide > 100 && high > 200, "{:?}", picture.area);
        // The drawn cigarette lies inside it.
        assert!(DRAWN.0.end <= picture.width && DRAWN.1.end + 3 < picture.height);
    }

    #[test]
    fn tells_the_story_in_order() {
        assert_eq!(scene(0.0), (Scene::Smoking(0.0), 1));
        assert!(matches!(scene(BURN + 1.0).0, Scene::Leaving(_)));
        assert_eq!(scene(BURN + WALK + 1.0).0, Scene::Away);
        assert!(matches!(
            scene(BURN + WALK + AWAY + 1.0).0,
            Scene::Returning(_)
        ));
        let round = BURN + WALK + AWAY + WALK;
        assert_eq!(scene(round + 5.0), (Scene::Smoking(5.0), 2));
    }

    #[test]
    fn every_scene_fills_its_space() {
        let times = [0.0, 30.0, BURN - 1.0, BURN + 1.5, BURN + WALK + 2.0];
        for seconds in times.into_iter().chain([BURN + WALK + AWAY + 1.0]) {
            for (columns, lines) in [(30, 23), (48, 33), (22, 12), (60, 50)] {
                for look in [(None, false), (Some(Mood::Startled), true)] {
                    let rows = rows_at(columns, lines, seconds, look);
                    assert_eq!(rows.len(), lines);
                    for row in &rows {
                        assert_eq!(row_width(row), columns, "{:?}", plain(row));
                    }
                }
                assert_eq!(row_width(&caption_at(columns, seconds)), columns);
            }
        }
    }

    #[test]
    fn the_cigarette_gets_shorter_and_smoke_moves() {
        let picture = picture();
        let mut dots = picture.dots.clone();
        let new = picture.add_cigarette(&mut dots, 0.0, EMBER[0], false);
        let old = picture.add_cigarette(&mut dots, 1.0, EMBER[0], false);
        assert!(new.0 > old.0 + 8.0);
        let calm = (None, false);
        assert_ne!(rows_at(40, 30, 20.0, calm), rows_at(40, 30, 21.0, calm));
        // The eyes follow the mood, and both moods look different.
        let looks = [None, Some(Mood::Wink), Some(Mood::Startled)]
            .map(|mood| rows_at(40, 30, 1.0, (mood, false)));
        assert!(looks[0] != looks[1] && looks[1] != looks[2] && looks[0] != looks[2]);
        // It looks over while work is going on.
        assert_ne!(
            rows_at(40, 30, 4.0, calm),
            rows_at(40, 30, 4.0, (None, true))
        );
        // The cigarette in the caption burns down as well.
        let long = plain(&caption_at(40, 0.0));
        let short = plain(&caption_at(40, BURN - 1.0));
        assert!(
            long.contains("Packung 1") && long.matches('━').count() == 12,
            "{long}"
        );
        assert_eq!(short.matches('━').count(), 4, "{short}");
        let away = rows_at(40, 30, BURN + WALK + 1.0, calm);
        assert!(away
            .iter()
            .any(|row| plain(row).contains("holt Packung Nr. 2")));
    }

    #[test]
    fn writes_the_name_in_two_sizes() {
        assert!(wordmark(NAME - 1, 5.0).is_empty());
        let small: Vec<String> = wordmark(NAME, 5.0).iter().map(|row| plain(row)).collect();
        assert_eq!(small[0], "█▀▀▀█ █▀▀▀▀ █▀▀▀▀ █▄  █ ▀▀█▀▀ █▀▀▀█");
        assert_eq!(small.len(), 4);
        // The large one has a shadow, a column to the right and a line below.
        let large = wordmark(100, 5.0);
        assert_eq!(large.len(), 8);
        assert!(large.iter().all(|row| row_width(row) == 2 * NAME + 1));
        // The gleam changes colors only.
        let gleaming = wordmark(100, 0.7);
        assert_ne!(large, gleaming);
        let text = |rows: &[Row]| rows.iter().map(|row| plain(row)).collect::<Vec<_>>();
        assert_eq!(text(&large), text(&gleaming));
    }

    #[test]
    fn keeps_its_shape_in_any_space() {
        assert_eq!(Mascot::size(10, 40), None);
        assert_eq!(Mascot::size(0, 0), None);
        let (columns, lines) = Mascot::size(34, 23).unwrap();
        assert!(columns <= 34 && lines <= 23);
        let (columns, lines) = Mascot::size(500, 500).unwrap();
        assert!(columns <= 100 && lines <= 69);
    }
}
