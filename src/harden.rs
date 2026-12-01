//! Per-request outline hardening against glyph fingerprinting.
//!
//! The base fonts are public, so an attacker can hash every glyph outline of
//! the base font once and map an obfuscated font back to real characters by
//! looking the hashes up. Hardening makes each generated glyph structurally
//! and numerically unique while keeping it visually identical:
//!
//! * segments are split at random positions (exact subdivision, the shape is
//!   unchanged but the point count and point sequence change);
//! * every contour starts at a random point, and contour order is shuffled;
//! * a small random affine transform (scale/shear/offset) is applied around
//!   the glyph centre;
//! * every point gets a sub-pixel random offset.
//!
//! This defeats exact and structural outline matching. It does not defeat
//! rendering the text and running OCR, which no font trick can prevent.

use kurbo::{Affine, BezPath, ParamCurve, PathEl, Point, QuadBez, Shape};
use rand::seq::SliceRandom;
use rand::{Rng, RngExt};

/// Probability that a segment is split in two.
const SPLIT_PROBABILITY: f64 = 0.3;
/// Maximum relative scale change per axis.
const MAX_SCALE: f64 = 0.012;
/// Maximum shear factor.
const MAX_SHEAR: f64 = 0.01;
/// Maximum glyph offset, as a fraction of units-per-em.
const MAX_OFFSET_EM: f64 = 0.004;
/// Maximum per-point offset, as a fraction of units-per-em.
const MAX_JITTER_EM: f64 = 0.002;

#[derive(Clone, Copy)]
enum Seg {
    Line(Point),
    Quad(Point, Point),
}

impl Seg {
    fn end(self) -> Point {
        match self {
            Seg::Line(p) | Seg::Quad(_, p) => p,
        }
    }
}

/// A closed contour: a start point and segments, the last ending at `start`.
struct Contour {
    start: Point,
    segs: Vec<Seg>,
}

/// Returns a hardened copy of a quadratic glyph path.
///
/// Paths containing cubic segments are returned unchanged (they are rejected
/// later when converted to `glyf`).
pub fn harden_path<R: Rng + ?Sized>(path: &BezPath, units_per_em: u16, rng: &mut R) -> BezPath {
    let Some(mut contours) = split_contours(path) else {
        return path.clone();
    };
    if contours.is_empty() {
        return BezPath::new();
    }

    for contour in &mut contours {
        split_segments(contour, rng);
        rotate_start(contour, rng);
    }
    contours.shuffle(rng);

    let em = f64::from(units_per_em);
    let affine = random_affine(path, em, rng);
    let jitter = MAX_JITTER_EM * em;
    let mut move_point = |p: Point| {
        let p = affine * p;
        Point::new(
            p.x + rng.random_range(-jitter..=jitter),
            p.y + rng.random_range(-jitter..=jitter),
        )
    };

    let mut out = BezPath::new();
    for contour in contours {
        let start = move_point(contour.start);
        out.move_to(start);
        let last = contour.segs.len() - 1;
        for (i, seg) in contour.segs.into_iter().enumerate() {
            match seg {
                // The closing line is implied by `close_path`.
                Seg::Line(_) if i == last => {}
                Seg::Line(p) => out.line_to(move_point(p)),
                Seg::Quad(c, _) if i == last => out.quad_to(move_point(c), start),
                Seg::Quad(c, p) => out.quad_to(move_point(c), move_point(p)),
            }
        }
        out.close_path();
    }
    out
}

/// Breaks a path into closed contours. Returns `None` if the path contains
/// cubic segments.
fn split_contours(path: &BezPath) -> Option<Vec<Contour>> {
    let mut contours = Vec::new();
    let mut current: Option<Contour> = None;
    let finish = |c: Option<Contour>, contours: &mut Vec<Contour>| {
        if let Some(mut c) = c {
            if c.segs.last().map(|s| s.end()) != Some(c.start) {
                c.segs.push(Seg::Line(c.start));
            }
            // A contour needs at least one real segment besides the closing line.
            if c.segs.len() >= 2 {
                contours.push(c);
            }
        }
    };
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                finish(current.take(), &mut contours);
                current = Some(Contour {
                    start: p,
                    segs: Vec::new(),
                });
            }
            PathEl::LineTo(p) => current.as_mut()?.segs.push(Seg::Line(p)),
            PathEl::QuadTo(c, p) => current.as_mut()?.segs.push(Seg::Quad(c, p)),
            PathEl::CurveTo(..) => return None,
            PathEl::ClosePath => finish(current.take(), &mut contours),
        }
    }
    finish(current, &mut contours);
    Some(contours)
}

/// Splits random segments at a random parameter. The geometry is unchanged.
fn split_segments<R: Rng + ?Sized>(contour: &mut Contour, rng: &mut R) {
    let mut out = Vec::with_capacity(contour.segs.len() * 2);
    let mut from = contour.start;
    for seg in contour.segs.drain(..) {
        if rng.random_bool(SPLIT_PROBABILITY) {
            let t = rng.random_range(0.35..0.65);
            match seg {
                Seg::Line(p) => {
                    out.push(Seg::Line(from.lerp(p, t)));
                    out.push(Seg::Line(p));
                }
                Seg::Quad(c, p) => {
                    let quad = QuadBez::new(from, c, p);
                    let (a, b) = (quad.subsegment(0.0..t), quad.subsegment(t..1.0));
                    out.push(Seg::Quad(a.p1, a.p2));
                    out.push(Seg::Quad(b.p1, b.p2));
                }
            }
        } else {
            out.push(seg);
        }
        from = seg.end();
    }
    contour.segs = out;
}

/// Starts the contour at a random on-curve point. The geometry is unchanged.
fn rotate_start<R: Rng + ?Sized>(contour: &mut Contour, rng: &mut R) {
    let k = rng.random_range(0..contour.segs.len());
    if k == 0 {
        return;
    }
    contour.start = contour.segs[k - 1].end();
    contour.segs.rotate_left(k);
}

/// A small random scale/shear/offset around the centre of the glyph.
fn random_affine<R: Rng + ?Sized>(path: &BezPath, em: f64, rng: &mut R) -> Affine {
    let center = path.bounding_box().center();
    let sx = 1.0 + rng.random_range(-MAX_SCALE..=MAX_SCALE);
    let sy = 1.0 + rng.random_range(-MAX_SCALE..=MAX_SCALE);
    let shear = rng.random_range(-MAX_SHEAR..=MAX_SHEAR);
    let max_offset = MAX_OFFSET_EM * em;
    let dx = rng.random_range(-max_offset..=max_offset);
    let dy = rng.random_range(-max_offset..=max_offset);
    Affine::translate((center.x + dx, center.y + dy))
        * Affine::new([sx, 0.0, shear, sy, 0.0, 0.0])
        * Affine::translate((-center.x, -center.y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn square_with_curve() -> BezPath {
        let mut p = BezPath::new();
        p.move_to((100.0, 0.0));
        p.line_to((500.0, 0.0));
        p.quad_to((600.0, 350.0), (500.0, 700.0));
        p.line_to((100.0, 700.0));
        p.close_path();
        p.move_to((200.0, 200.0));
        p.line_to((200.0, 500.0));
        p.line_to((400.0, 500.0));
        p.line_to((400.0, 200.0));
        p.close_path();
        p
    }

    fn rng(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    #[test]
    fn hardened_path_stays_close_to_original() {
        let original = square_with_curve();
        let ob = original.bounding_box();
        for seed in 0..50 {
            let hb = harden_path(&original, 1000, &mut rng(seed)).bounding_box();
            // scale 1.2% of 600 + offset 4 + jitter 2 → well under 15 units
            for (a, b) in [
                (ob.x0, hb.x0),
                (ob.y0, hb.y0),
                (ob.x1, hb.x1),
                (ob.y1, hb.y1),
            ] {
                assert!((a - b).abs() < 15.0, "seed {seed}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn hardened_area_is_preserved() {
        let original = square_with_curve();
        let a0 = original.area().abs();
        for seed in 0..20 {
            let a1 = harden_path(&original, 1000, &mut rng(seed)).area().abs();
            assert!((a0 - a1).abs() / a0 < 0.04, "seed {seed}: {a0} vs {a1}");
        }
    }

    #[test]
    fn hardening_changes_points_and_differs_per_run() {
        let original = square_with_curve();
        let a = harden_path(&original, 1000, &mut rng(1));
        let b = harden_path(&original, 1000, &mut rng(2));
        assert_ne!(a, original);
        assert_ne!(a, b);
    }

    #[test]
    fn hardening_is_deterministic_for_a_seed() {
        let original = square_with_curve();
        assert_eq!(
            harden_path(&original, 1000, &mut rng(7)),
            harden_path(&original, 1000, &mut rng(7))
        );
    }

    #[test]
    fn hardening_keeps_contour_count_and_closes_contours() {
        let original = square_with_curve();
        let hardened = harden_path(&original, 1000, &mut rng(3));
        let moves = |p: &BezPath| {
            p.elements()
                .iter()
                .filter(|e| matches!(e, PathEl::MoveTo(_)))
                .count()
        };
        let closes = hardened
            .elements()
            .iter()
            .filter(|e| matches!(e, PathEl::ClosePath))
            .count();
        assert_eq!(moves(&hardened), moves(&original));
        assert_eq!(closes, moves(&original));
    }

    #[test]
    fn split_and_rotate_do_not_change_geometry() {
        let original = square_with_curve();
        let mut contours = split_contours(&original).unwrap();
        let mut r = rng(11);
        for c in &mut contours {
            split_segments(c, &mut r);
            rotate_start(c, &mut r);
        }
        let mut rebuilt = BezPath::new();
        for c in contours {
            rebuilt.move_to(c.start);
            for s in c.segs {
                match s {
                    Seg::Line(p) => rebuilt.line_to(p),
                    Seg::Quad(c, p) => rebuilt.quad_to(c, p),
                }
            }
            rebuilt.close_path();
        }
        assert!((rebuilt.area() - original.area()).abs() < 1e-6);
        assert_eq!(rebuilt.bounding_box(), original.bounding_box());
    }

    #[test]
    fn empty_path_stays_empty() {
        assert!(
            harden_path(&BezPath::new(), 1000, &mut rng(0))
                .elements()
                .is_empty()
        );
    }

    #[test]
    fn cubic_path_is_left_untouched() {
        let mut p = BezPath::new();
        p.move_to((0.0, 0.0));
        p.curve_to((1.0, 1.0), (2.0, 1.0), (3.0, 0.0));
        p.close_path();
        assert_eq!(harden_path(&p, 1000, &mut rng(0)), p);
    }
}
