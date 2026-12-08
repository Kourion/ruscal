//! Places the call-count labels of edges.
//!
//! A label sits on a straight piece of its own edge's route, clear of every
//! box and every other label, and as little as possible on top of other
//! edges. Among the free spots it prefers the middle of long pieces. Edges
//! with the fewest free spots choose first, so crowded places are shared
//! fairly.
//!
//! Input and output are plain coordinates; this file knows nothing about
//! scenes or renderers.

use std::collections::HashMap;

/// Label rectangle (width, height) for a number with `digits` digits.
pub fn size(digits: usize) -> [f32; 2] {
    [digits as f32 * 6.2 + 10.0, 14.0]
}

/// Centre of each wanted label (`sizes[i]` is `Some`), or `None`.
/// `boxes` are `[left, top, right, bottom]`.
pub fn place(
    routes: &[Vec<[f32; 2]>],
    sizes: &[Option<[f32; 2]>],
    boxes: &[[f32; 4]],
) -> Vec<Option<[f32; 2]>> {
    let mut box_grid = Grid::default();
    for (i, b) in boxes.iter().enumerate() {
        box_grid.insert(i, *b);
    }
    // Every straight piece of every route, with the route it belongs to.
    let mut pieces: Vec<(usize, [f32; 2], [f32; 2])> = Vec::new();
    let mut piece_grid = Grid::default();
    for (i, route) in routes.iter().enumerate() {
        for w in route.windows(2) {
            piece_grid.insert(pieces.len(), segment_rect(w[0], w[1]));
            pieces.push((i, w[0], w[1]));
        }
    }
    let world = World {
        boxes,
        box_grid,
        pieces,
        piece_grid,
    };
    let candidates: Vec<Vec<Candidate>> = routes
        .iter()
        .zip(sizes)
        .enumerate()
        .map(|(i, (route, size))| match size {
            Some(size) => candidates(i, route, *size, &world),
            None => Vec::new(),
        })
        .collect();
    let mut order: Vec<usize> = (0..routes.len()).filter(|&i| sizes[i].is_some()).collect();
    order.sort_by_key(|&i| (candidates[i].len(), i));

    let mut placed: Vec<[f32; 4]> = Vec::new();
    let mut placed_grid = Grid::default();
    let mut result = vec![None; routes.len()];
    for i in order {
        let size = sizes[i].expect("only wanted labels are ordered");
        let free = candidates[i]
            .iter()
            .filter(|c| {
                let r = rect(c.center, size, 3.0);
                !placed_grid
                    .near(&r)
                    .into_iter()
                    .any(|p| overlaps(&r, &placed[p]))
            })
            .min_by(|a, b| a.cost.total_cmp(&b.cost));
        let center = match free {
            Some(c) => c.center,
            // Nowhere free: the middle of the longest piece, as before.
            None => match longest_middle(&routes[i]) {
                Some(center) => center,
                None => continue,
            },
        };
        let r = rect(center, size, 0.0);
        placed_grid.insert(placed.len(), r);
        placed.push(r);
        result[i] = Some(center);
    }
    result
}

struct Candidate {
    center: [f32; 2],
    cost: f32,
}

/// The boxes and the pieces of all routes, indexed by where they are.
struct World<'a> {
    boxes: &'a [[f32; 4]],
    box_grid: Grid,
    pieces: Vec<(usize, [f32; 2], [f32; 2])>,
    piece_grid: Grid,
}

/// Side of a [`Grid`] cell, a few labels wide.
const CELL: f32 = 64.0;

/// Rectangles by the grid cells they cover, so that what lies near a spot
/// is found without looking at everything.
#[derive(Default)]
struct Grid {
    cells: HashMap<(i32, i32), Vec<usize>>,
}

impl Grid {
    fn insert(&mut self, id: usize, r: [f32; 4]) {
        for cell in cells(&r) {
            self.cells.entry(cell).or_default().push(id);
        }
    }

    /// Everything whose rectangle shares a cell with `r`, each once.
    fn near(&self, r: &[f32; 4]) -> Vec<usize> {
        let mut out: Vec<usize> = cells(r)
            .filter_map(|cell| self.cells.get(&cell))
            .flatten()
            .copied()
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

fn cells(r: &[f32; 4]) -> impl Iterator<Item = (i32, i32)> {
    let cell = |v: f32| (v / CELL).floor() as i32;
    let (x0, x1, y0, y1) = (cell(r[0]), cell(r[2]), cell(r[1]), cell(r[3]));
    (x0..=x1).flat_map(move |x| (y0..=y1).map(move |y| (x, y)))
}

fn segment_rect(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[0].max(b[0]),
        a[1].max(b[1]),
    ]
}

/// At most this many spots are tried along one straight piece.
const MAX_SPOTS: f32 = 64.0;

/// Spots along the straight pieces of route `own` that do not touch a box.
fn candidates(own: usize, route: &[[f32; 2]], size: [f32; 2], world: &World) -> Vec<Candidate> {
    let mut out = Vec::new();
    let pieces = route.len().saturating_sub(1);
    for (k, w) in route.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let horizontal = (a[1] - b[1]).abs() < 0.5;
        let length = if horizontal {
            (b[0] - a[0]).abs()
        } else {
            (b[1] - a[1]).abs()
        };
        // Room along the piece: half the label plus a little, more before
        // the arrowhead on the last piece.
        let along = if horizontal { size[0] } else { size[1] };
        let start_room = along / 2.0 + 4.0;
        let end_room = along / 2.0 + if k + 1 == pieces { 14.0 } else { 4.0 };
        if length < start_room + end_room {
            continue;
        }
        let mut offsets = vec![length / 2.0];
        let step = ((length - start_room - end_room) / MAX_SPOTS).max(6.0);
        let mut t = start_room;
        while t <= length - end_room {
            offsets.push(t);
            t += step;
        }
        for t in offsets {
            let t = t.clamp(start_room, length - end_room);
            let f = t / length;
            let center = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
            let r = rect(center, size, 2.0);
            if world
                .box_grid
                .near(&r)
                .into_iter()
                .any(|bx| overlaps(&r, &world.boxes[bx]))
            {
                continue;
            }
            let lines_under = world
                .piece_grid
                .near(&r)
                .into_iter()
                .filter(|&p| {
                    let (route, a, b) = world.pieces[p];
                    route != own && touches(&r, a, b)
                })
                .count();
            let off_middle = (t - length / 2.0).abs() / length.max(1.0);
            let cost = lines_under as f32 * 100.0 + off_middle * 10.0 - length.min(400.0) * 0.02;
            out.push(Candidate { center, cost });
        }
    }
    out
}

fn longest_middle(route: &[[f32; 2]]) -> Option<[f32; 2]> {
    route
        .windows(2)
        .max_by(|a, b| span(a).total_cmp(&span(b)))
        .map(|w| [(w[0][0] + w[1][0]) / 2.0, (w[0][1] + w[1][1]) / 2.0])
}

fn span(w: &[[f32; 2]]) -> f32 {
    (w[1][0] - w[0][0]).abs() + (w[1][1] - w[0][1]).abs()
}

fn rect(center: [f32; 2], size: [f32; 2], margin: f32) -> [f32; 4] {
    [
        center[0] - size[0] / 2.0 - margin,
        center[1] - size[1] / 2.0 - margin,
        center[0] + size[0] / 2.0 + margin,
        center[1] + size[1] / 2.0 + margin,
    ]
}

fn overlaps(a: &[f32; 4], b: &[f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Does the axis-parallel segment a–b pass through rectangle r?
fn touches(r: &[f32; 4], a: [f32; 2], b: [f32; 2]) -> bool {
    let (x0, x1) = (a[0].min(b[0]), a[0].max(b[0]));
    let (y0, y1) = (a[1].min(b[1]), a[1].max(b[1]));
    x0 <= r[2] && x1 >= r[0] && y0 <= r[3] && y1 >= r[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_sits_in_the_middle_of_a_free_line() {
        let routes = vec![vec![[0.0, 0.0], [0.0, 200.0]]];
        let placed = place(&routes, &[Some(size(1))], &[]);
        assert_eq!(placed, vec![Some([0.0, 100.0])]);
    }

    #[test]
    fn neighbouring_labels_do_not_overlap() {
        // Two parallel lines 12 apart: labels must not share the same spot.
        let routes = vec![
            vec![[0.0, 0.0], [0.0, 200.0]],
            vec![[12.0, 0.0], [12.0, 200.0]],
        ];
        let sizes = [Some(size(1)), Some(size(1))];
        let placed = place(&routes, &sizes, &[]);
        let (a, b) = (placed[0].unwrap(), placed[1].unwrap());
        assert!(
            !overlaps(&rect(a, size(1), 0.0), &rect(b, size(1), 0.0)),
            "{a:?} {b:?}"
        );
    }

    #[test]
    fn many_labels_are_placed_quickly() {
        // A grid of 3000 crossing lines, each 4000 long: every label is
        // checked against what lies near it, not against everything.
        let mut routes = Vec::new();
        for i in 0..1500 {
            let x = i as f32 * 3.0;
            routes.push(vec![[x, 0.0], [x, 4000.0]]);
            routes.push(vec![[0.0, x], [4000.0, x]]);
        }
        let sizes = vec![Some(size(2)); routes.len()];
        let started = std::time::Instant::now();
        let placed = place(&routes, &sizes, &[]);
        assert!(placed.iter().all(Option::is_some));
        assert!(
            started.elapsed().as_secs() < 20,
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn labels_avoid_boxes() {
        let routes = vec![vec![[0.0, 0.0], [0.0, 200.0]]];
        let boxes = [[-50.0, 80.0, 50.0, 120.0]];
        let center = place(&routes, &[Some(size(2))], &boxes)[0].unwrap();
        assert!(
            !overlaps(&rect(center, size(2), 0.0), &boxes[0]),
            "{center:?}"
        );
    }
}
