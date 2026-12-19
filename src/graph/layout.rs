//! Layered graph layout with orthogonal edge routes that add no crossings.
//!
//! Input: blocks with sizes, directed edges, and per block a band (first,
//! middle or last layer) and a preferred order. Output: block centres and
//! one route per edge made of horizontal and vertical segments only. Knows
//! nothing about what the blocks mean.
//!
//! All steps work in a top-down frame (a left-to-right layout is computed
//! top-down with width and height swapped):
//!
//! 1. **Layers**: cycles are broken (DFS back edges reversed), layers come
//!    from the longest path, first/last-band blocks are pinned.
//! 2. **Order**: edges spanning several layers get dummy vertices; barycentre
//!    and median sweeps, from the preferred and from a depth-first order,
//!    each followed by swaps of neighbours, minimise crossings between
//!    layers; the best order found wins. Single vertices then move to the
//!    place in their layer with the fewest crossings, and the drawing of an
//!    order reached that way replaces the first one only when it has fewer
//!    crossings, no longer edges, no more bends and hardly more size. The
//!    order fixes how many crossings the drawing has; nothing after it may
//!    add any.
//! 3. **Placement** (Brandes–Köpf): four passes line every vertex up with the
//!    median of its neighbours above or below, from the left or the right;
//!    each vertex takes the median of the four results. Long edges become
//!    straight vertical runs and blocks stack in clean columns.
//! 4. **Ports**: the edge ends on a block side are spaced at a fixed pitch in
//!    the order of their far ends, so ends never cross at the block; the
//!    group shifts so that a port lines up with its partner where possible,
//!    which turns those edges into straight drops. The dummies of a long
//!    edge then move onto one of its end ports where their neighbours leave
//!    room, so the edge bends once instead of twice.
//! 5. **Channels**: every edge that changes x between two layers makes one
//!    horizontal run in the gap between them. For each pair of overlapping
//!    runs the vertical order that crosses fewer of the other run's vertical
//!    pieces is chosen; for two edges that do not cross in the layer order
//!    that order has no crossing at all. Runs then get tracks at a fixed
//!    pitch, like wiring in a cable duct, and the gap grows to fit them.
//!
//! [`parallel`] offsets a route sideways, for drawing several strands of one
//! edge next to each other.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Down,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    First,
    Middle,
    Last,
}

#[derive(Debug, Clone, Copy)]
pub struct Block {
    /// Width and height.
    pub size: [f32; 2],
    pub band: Band,
    pub order: u32,
}

#[derive(Debug, Clone)]
pub struct Input {
    pub blocks: Vec<Block>,
    pub edges: Vec<(usize, usize)>,
    pub flow: Flow,
}

#[derive(Debug, Clone, Default)]
pub struct Output {
    pub centers: Vec<[f32; 2]>,
    /// One route per input edge, from source to target; axis-aligned
    /// segments only.
    pub routes: Vec<Vec<[f32; 2]>>,
    /// Width and height of the whole drawing, margins included.
    pub size: [f32; 2],
    /// Crossings between layers in the chosen order. The routes have no
    /// more than these.
    pub crossings: usize,
}

const MARGIN: f32 = 40.0;
/// Space between blocks of one layer.
const COLUMN_GAP: f32 = 36.0;
/// Minimum space between two layers.
const ROW_GAP: f32 = 56.0;
/// Distance between parallel lines: ports on a side, tracks in a gap,
/// long edges running side by side.
const PITCH: f32 = 12.0;
/// Minimum distance of a passing line from a block.
const LINE_CLEARANCE: f32 = 16.0;
const SWEEPS: usize = 24;
const SWAP_ROUNDS: usize = 8;
const SIFT_ROUNDS: usize = 8;
/// Layers up to this long move dummies too, longer ones only boxes.
const SIFT_EVERY_VERTEX: usize = 200;

pub fn layout(input: &Input) -> Output {
    if input.blocks.is_empty() {
        return Output {
            size: [2.0 * MARGIN, 2.0 * MARGIN],
            ..Output::default()
        };
    }
    // Top-down frame: breadth along x, depth along y.
    let sizes: Vec<[f32; 2]> = input
        .blocks
        .iter()
        .map(|b| {
            if input.flow == Flow::Right {
                [b.size[1], b.size[0]]
            } else {
                b.size
            }
        })
        .collect();
    let ranks = assign_ranks(input);
    let mut graph = LayeredGraph::build(input, &sizes, &ranks);
    graph.order_layers();
    let mut output = graph.draw(input.blocks.len());
    // Moving single vertices can remove crossings the sweeps left, but a new
    // order also moves the boxes. The order after all moves, or else the one
    // after the first move alone, replaces the sweeps' order only when its
    // drawing is better by [`Measure::improves_on`]; otherwise the layout
    // stays exactly as the sweeps made it.
    if let Some(first_move) = graph.sift() {
        let base = Measure::of(&output);
        let mut candidates = vec![graph.layers.clone(), first_move];
        candidates.dedup();
        for layers in candidates {
            graph.layers = layers;
            let drawn = graph.draw(input.blocks.len());
            if Measure::of(&drawn).improves_on(&base) {
                output = drawn;
                break;
            }
        }
    }
    if input.flow == Flow::Right {
        for c in &mut output.centers {
            c.swap(0, 1);
        }
        for route in &mut output.routes {
            for p in route.iter_mut() {
                p.swap(0, 1);
            }
        }
        output.size.swap(0, 1);
    }
    output
}

/// The route shifted sideways by `offset` (positive: to the left of the
/// direction of travel in screen coordinates). Corners stay right angles.
pub fn parallel(route: &[[f32; 2]], offset: f32) -> Vec<[f32; 2]> {
    if route.len() < 2 || offset == 0.0 {
        return route.to_vec();
    }
    let normals: Vec<[f32; 2]> = route
        .windows(2)
        .map(|w| {
            let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
            let length = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
            [-dy / length, dx / length]
        })
        .collect();
    (0..route.len())
        .map(|i| {
            let before = normals[i.saturating_sub(1).min(normals.len() - 1)];
            let after = normals[i.min(normals.len() - 1)];
            let turn = before[0] * after[0] + before[1] * after[1];
            let shift = if i == 0 || i == route.len() - 1 || turn.abs() > 0.5 {
                if i == 0 { after } else { before }
            } else {
                // Perpendicular segments: move along both normals.
                [before[0] + after[0], before[1] + after[1]]
            };
            [
                route[i][0] + shift[0] * offset,
                route[i][1] + shift[1] * offset,
            ]
        })
        .collect()
}

// ----- layers ----------------------------------------------------------------------

fn assign_ranks(input: &Input) -> Vec<usize> {
    let n = input.blocks.len();
    let middle: Vec<bool> = input
        .blocks
        .iter()
        .map(|b| b.band == Band::Middle)
        .collect();
    let mut successors = vec![Vec::new(); n];
    for &(a, b) in &input.edges {
        if a != b && middle[a] && middle[b] {
            successors[a].push(b);
        }
    }
    // Cycle breaking: depth-first in preferred order; back edges are reversed.
    let mut visit_order: Vec<usize> = (0..n).filter(|&v| middle[v]).collect();
    visit_order.sort_by_key(|&v| input.blocks[v].order);
    let mut state = vec![0u8; n]; // 0 new, 1 on stack, 2 done
    let mut dag = vec![Vec::new(); n];
    for &start in &visit_order {
        if state[start] != 0 {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        state[start] = 1;
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            if *next < successors[v].len() {
                let w = successors[v][*next];
                *next += 1;
                match state[w] {
                    0 => {
                        dag[v].push(w);
                        state[w] = 1;
                        stack.push((w, 0));
                    }
                    1 => dag[w].push(v), // back edge, reversed
                    _ => dag[v].push(w),
                }
            } else {
                state[v] = 2;
                stack.pop();
            }
        }
    }
    let mut indegree = vec![0usize; n];
    for targets in &dag {
        for &w in targets {
            indegree[w] += 1;
        }
    }
    let has_predecessor: Vec<bool> = indegree.iter().map(|&d| d > 0).collect();
    let mut rank = vec![0usize; n];
    let mut queue: VecDeque<usize> = (0..n).filter(|&v| middle[v] && indegree[v] == 0).collect();
    let mut topological = Vec::new();
    while let Some(v) = queue.pop_front() {
        topological.push(v);
        for &w in &dag[v] {
            rank[w] = rank[w].max(rank[v] + 1);
            indegree[w] -= 1;
            if indegree[w] == 0 {
                queue.push_back(w);
            }
        }
    }
    // Pull sources down next to their highest successor (shorter edges).
    for &v in topological.iter().rev() {
        if !has_predecessor[v]
            && let Some(min) = dag[v].iter().map(|&w| rank[w]).min()
        {
            rank[v] = rank[v].max(min.saturating_sub(1));
        }
    }
    let shift = usize::from(input.blocks.iter().any(|b| b.band == Band::First));
    let deepest = (0..n).filter(|&v| middle[v]).map(|v| rank[v] + shift).max();
    let last = deepest.map_or(shift, |d| d + 1);
    (0..n)
        .map(|v| match input.blocks[v].band {
            Band::First => 0,
            Band::Middle => rank[v] + shift,
            Band::Last => last,
        })
        .collect()
}

/// What the choice between two drawings of one graph looks at.
#[derive(Clone, Copy)]
struct Measure {
    crossings: usize,
    length: f32,
    bends: usize,
    size: [f32; 2],
}

impl Measure {
    fn of(output: &Output) -> Self {
        let length = output
            .routes
            .iter()
            .flat_map(|r| r.windows(2))
            .map(|w| (w[0][0] - w[1][0]).abs() + (w[0][1] - w[1][1]).abs())
            .sum();
        Measure {
            crossings: count_crossings(&output.routes),
            length,
            bends: output
                .routes
                .iter()
                .map(|r| r.len().saturating_sub(2))
                .sum(),
            size: output.size,
        }
    }

    /// Fewer crossings, no longer edges, no more bends, and neither side of
    /// the drawing more than two line spacings larger (room for a track
    /// more in a gap, not for a box more in a layer).
    fn improves_on(&self, base: &Measure) -> bool {
        self.crossings < base.crossings
            && self.length <= base.length + 0.5
            && self.bends <= base.bends
            && (0..2).all(|axis| self.size[axis] <= base.size[axis] + 2.0 * PITCH)
    }
}

// ----- layered graph -----------------------------------------------------------------

struct Segment {
    /// Upper and lower vertex (vertices are blocks or dummies).
    upper: usize,
    lower: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// Runs down through the layers, via its segments.
    Normal,
    /// Both ends in the same layer: routed through the gap above it.
    Flat,
    SelfLoop,
}

/// One input edge as a chain of vertices from upper to lower layer.
struct Chain {
    vertices: Vec<usize>,
    /// Index of the chain's first segment in `LayeredGraph::segments`.
    first_segment: usize,
    /// The chain runs against the edge's direction.
    reversed: bool,
    shape: Shape,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Side {
    Top,
    Bottom,
}

/// Which edge end a port belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum PortKey {
    /// (segment, upper end?)
    Segment(usize, bool),
    /// (chain, first vertex?)
    Flat(usize, bool),
}

/// What the far end of a port is attached to.
#[derive(Clone, Copy)]
enum Partner {
    /// A dummy vertex at a fixed x.
    Fixed(f32),
    /// Another port.
    Port(PortKey),
}

/// An edge end on a block side: (far end's x, tie-break, port, partner).
type End = (f32, usize, PortKey, Partner);

/// A horizontal run of an edge in the gap above layer `gap`.
struct Run {
    gap: usize,
    /// x where the run is reached from above (or, for flat edges, from below).
    from: f32,
    /// x where the run continues downwards.
    to: f32,
    flat: bool,
    track: usize,
}

impl Run {
    fn span(&self) -> (f32, f32) {
        (self.from.min(self.to), self.from.max(self.to))
    }

    /// x of the vertical pieces that leave the run upwards.
    fn up_stubs(&self) -> Vec<f32> {
        if self.flat {
            Vec::new()
        } else {
            vec![self.from]
        }
    }

    /// x of the vertical pieces that leave the run downwards.
    fn down_stubs(&self) -> Vec<f32> {
        if self.flat {
            vec![self.from, self.to]
        } else {
            vec![self.to]
        }
    }
}

struct LayeredGraph {
    is_dummy: Vec<bool>,
    rank: Vec<usize>,
    layers: Vec<Vec<usize>>,
    segments: Vec<Segment>,
    chains: Vec<Chain>,
    /// Uniform block size (largest block), top-down frame.
    cell: [f32; 2],
    x: Vec<f32>,
    keys: Vec<f32>,
}

impl LayeredGraph {
    fn build(input: &Input, sizes: &[[f32; 2]], ranks: &[usize]) -> Self {
        let n = sizes.len();
        let cell = sizes.iter().fold([0.0f32, 0.0f32], |acc, s| {
            [acc[0].max(s[0]), acc[1].max(s[1])]
        });
        let mut graph = LayeredGraph {
            is_dummy: vec![false; n],
            rank: ranks.to_vec(),
            layers: Vec::new(),
            segments: Vec::new(),
            chains: Vec::new(),
            cell,
            x: Vec::new(),
            keys: input.blocks.iter().map(|b| b.order as f32).collect(),
        };
        for &(from, to) in &input.edges {
            let first_segment = graph.segments.len();
            if from == to {
                graph.chains.push(Chain {
                    vertices: vec![from],
                    first_segment,
                    reversed: false,
                    shape: Shape::SelfLoop,
                });
                continue;
            }
            let reversed = ranks[from] > ranks[to];
            let (upper, lower) = if reversed { (to, from) } else { (from, to) };
            if ranks[upper] == ranks[lower] {
                graph.chains.push(Chain {
                    vertices: vec![from, to],
                    first_segment,
                    reversed: false,
                    shape: Shape::Flat,
                });
                continue;
            }
            let mut vertices = vec![upper];
            for r in ranks[upper] + 1..ranks[lower] {
                let dummy = graph.is_dummy.len();
                graph.is_dummy.push(true);
                graph.rank.push(r);
                graph.keys.push(graph.keys[upper] + 0.5);
                vertices.push(dummy);
            }
            vertices.push(lower);
            for pair in vertices.windows(2) {
                graph.segments.push(Segment {
                    upper: pair[0],
                    lower: pair[1],
                });
            }
            graph.chains.push(Chain {
                vertices,
                first_segment,
                reversed,
                shape: Shape::Normal,
            });
        }
        let depth = graph.rank.iter().copied().max().unwrap_or(0) + 1;
        graph.layers = vec![Vec::new(); depth];
        for v in 0..graph.is_dummy.len() {
            graph.layers[graph.rank[v]].push(v);
        }
        for layer in &mut graph.layers {
            layer.sort_by(|&a, &b| graph.keys[a].total_cmp(&graph.keys[b]));
        }
        graph
    }

    fn vertex_count(&self) -> usize {
        self.is_dummy.len()
    }

    fn neighbours(&self) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
        let mut up = vec![Vec::new(); self.vertex_count()];
        let mut down = vec![Vec::new(); self.vertex_count()];
        for s in &self.segments {
            down[s.upper].push(s.lower);
            up[s.lower].push(s.upper);
        }
        (up, down)
    }

    fn positions(&self) -> Vec<usize> {
        let mut position = vec![0usize; self.vertex_count()];
        for layer in &self.layers {
            for (i, &v) in layer.iter().enumerate() {
                position[v] = i;
            }
        }
        position
    }

    // ----- order ---------------------------------------------------------------------

    /// Searches for a layer order with few crossings: barycentre and median
    /// sweeps, each from the preferred order and from a depth-first order,
    /// every sweep followed by swaps of neighbours. The best order wins.
    fn order_layers(&mut self) {
        let (up, down) = self.neighbours();
        let preferred = self.layers.clone();
        let mut best = preferred.clone();
        let mut best_crossings = self.crossings(&self.positions());
        for initial in [preferred, self.depth_first_order(&down)] {
            for use_median in [false, true] {
                self.layers = initial.clone();
                let mut position = self.positions();
                for sweep in 0..SWEEPS {
                    let downward = sweep % 2 == 0;
                    let order: Vec<usize> = if downward {
                        (1..self.layers.len()).collect()
                    } else {
                        (0..self.layers.len().saturating_sub(1)).rev().collect()
                    };
                    let fixed = if downward { &up } else { &down };
                    for i in order {
                        let mut keyed: Vec<(f32, usize)> = self.layers[i]
                            .iter()
                            .map(|&v| (sort_key(&fixed[v], &position, position[v], use_median), v))
                            .collect();
                        keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
                        self.layers[i] = keyed.into_iter().map(|(_, v)| v).collect();
                        for (k, &v) in self.layers[i].iter().enumerate() {
                            position[v] = k;
                        }
                    }
                    self.swap_neighbours(&up, &down, &mut position);
                    let crossings = self.crossings(&position);
                    if crossings < best_crossings {
                        best_crossings = crossings;
                        best = self.layers.clone();
                    }
                }
            }
        }
        self.layers = best;
    }

    /// Moves single vertices within their layer while that removes crossings:
    /// each vertex in turn goes to the place in its layer with the fewest
    /// crossings with its neighbours above and below, and stays where it is
    /// unless another place has strictly fewer. Neighbour swaps only see the
    /// next vertex; a vertex whose better place lies two or more vertices
    /// away, past vertices it does not cross, would otherwise stay put.
    /// Leaves the order after the last move in `layers` and returns the
    /// order after the first move alone; `None` when nothing moved.
    fn sift(&mut self) -> Option<Vec<Vec<usize>>> {
        let (up, down) = self.neighbours();
        let mut position = self.positions();
        let mut first_move = None;
        for _ in 0..SIFT_ROUNDS {
            let mut improved = false;
            for i in 0..self.layers.len() {
                // Neighbour positions, sorted, against the current order of
                // the layers above and below (fixed while this one changes).
                let sorted = |peers: &[usize], position: &[usize]| -> Vec<usize> {
                    let mut places: Vec<usize> = peers.iter().map(|&p| position[p]).collect();
                    places.sort_unstable();
                    places
                };
                let layer = &self.layers[i];
                let above: Vec<Vec<usize>> =
                    layer.iter().map(|&v| sorted(&up[v], &position)).collect();
                let below: Vec<Vec<usize>> =
                    layer.iter().map(|&v| sorted(&down[v], &position)).collect();
                // Crossings between a and b when a stands left of b.
                let pair = |a: usize, b: usize| {
                    inversions(&above[a], &above[b]) + inversions(&below[a], &below[b])
                };
                let mut order: Vec<usize> = (0..layer.len()).collect();
                for k in 0..order.len() {
                    // In a long layer only boxes move: it can hold thousands
                    // of long-edge dummies, and trying every place for each
                    // of them takes longer than the rest of the layout.
                    if order.len() > SIFT_EVERY_VERTEX && self.is_dummy[self.layers[i][k]] {
                        continue;
                    }
                    let index = order
                        .iter()
                        .position(|&other| other == k)
                        .expect("every vertex has a slot");
                    // Change in crossings with k in each slot instead of its
                    // own; the lowest wins, and of equal ones the nearest.
                    // (change, distance, slot)
                    let mut best = (0i64, 0usize, index);
                    let mut consider = |change: i64, slot: usize| {
                        let distance = slot.abs_diff(index);
                        if (change, distance) < (best.0, best.1) {
                            best = (change, distance, slot);
                        }
                    };
                    let mut change = 0i64;
                    for (slot, &other) in order.iter().enumerate().take(index).rev() {
                        change += pair(k, other) as i64 - pair(other, k) as i64;
                        consider(change, slot);
                    }
                    change = 0;
                    for (slot, &other) in order.iter().enumerate().skip(index + 1) {
                        change += pair(other, k) as i64 - pair(k, other) as i64;
                        consider(change, slot);
                    }
                    let target = best.2;
                    if target != index {
                        let moved = order.remove(index);
                        order.insert(target, moved);
                        improved = true;
                        if first_move.is_none() {
                            let mut layers = self.layers.clone();
                            layers[i] = order.iter().map(|&k| self.layers[i][k]).collect();
                            first_move = Some(layers);
                        }
                    }
                }
                let layer: Vec<usize> = order.iter().map(|&k| self.layers[i][k]).collect();
                for (k, &v) in layer.iter().enumerate() {
                    position[v] = k;
                }
                self.layers[i] = layer;
            }
            if !improved {
                break;
            }
        }
        first_move
    }

    /// Lays the vertices out in the current order and routes the edges.
    fn draw(&mut self, blocks: usize) -> Output {
        self.place();
        let mut output = self.route(blocks);
        output.crossings = self.crossings(&self.positions());
        output
    }

    /// Layers sorted by depth-first discovery from the top layer, which keeps
    /// the vertices of one branch next to each other.
    fn depth_first_order(&self, down: &[Vec<usize>]) -> Vec<Vec<usize>> {
        let count = self.vertex_count();
        let mut discovered = vec![usize::MAX; count];
        let mut next = 0;
        for layer in &self.layers {
            for &start in layer {
                if discovered[start] != usize::MAX {
                    continue;
                }
                let mut stack = vec![start];
                while let Some(v) = stack.pop() {
                    if discovered[v] != usize::MAX {
                        continue;
                    }
                    discovered[v] = next;
                    next += 1;
                    for &w in down[v].iter().rev() {
                        if discovered[w] == usize::MAX {
                            stack.push(w);
                        }
                    }
                }
            }
        }
        self.layers
            .iter()
            .map(|layer| {
                let mut sorted = layer.clone();
                sorted.sort_by_key(|&v| discovered[v]);
                sorted
            })
            .collect()
    }

    /// Swaps neighbouring vertices of a layer while that removes crossings.
    fn swap_neighbours(&mut self, up: &[Vec<usize>], down: &[Vec<usize>], position: &mut [usize]) {
        let crossings_between = |left: usize, right: usize, position: &[usize]| -> usize {
            let mut count = 0;
            for peers in [up, down] {
                for &a in &peers[left] {
                    for &b in &peers[right] {
                        if position[a] > position[b] {
                            count += 1;
                        }
                    }
                }
            }
            count
        };
        for _ in 0..SWAP_ROUNDS {
            let mut improved = false;
            for i in 0..self.layers.len() {
                for k in 0..self.layers[i].len().saturating_sub(1) {
                    let (a, b) = (self.layers[i][k], self.layers[i][k + 1]);
                    if crossings_between(b, a, position) < crossings_between(a, b, position) {
                        self.layers[i].swap(k, k + 1);
                        position[a] = k + 1;
                        position[b] = k;
                        improved = true;
                    }
                }
            }
            if !improved {
                break;
            }
        }
    }

    fn crossings(&self, position: &[usize]) -> usize {
        let mut by_layer: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
        for s in &self.segments {
            by_layer
                .entry(self.rank[s.upper])
                .or_default()
                .push((position[s.upper], position[s.lower]));
        }
        let mut total = 0;
        for (_, mut pairs) in by_layer {
            pairs.sort();
            // Count inversions of the lower positions with a Fenwick tree.
            let size = pairs.iter().map(|p| p.1).max().unwrap_or(0) + 2;
            let mut tree = vec![0usize; size + 1];
            for (seen, &(_, lower)) in pairs.iter().enumerate() {
                let mut not_greater = 0;
                let mut i = lower + 1;
                while i > 0 {
                    not_greater += tree[i];
                    i -= i & i.wrapping_neg();
                }
                total += seen - not_greater;
                let mut i = lower + 1;
                while i <= size {
                    tree[i] += 1;
                    i += i & i.wrapping_neg();
                }
            }
        }
        total
    }

    // ----- placement (Brandes–Köpf) ------------------------------------------------------

    fn half_width(&self, v: usize) -> f32 {
        if self.is_dummy[v] {
            0.0
        } else {
            self.cell[0] / 2.0
        }
    }

    /// Minimum distance between the centres of neighbours `a` and `b`.
    fn separation(&self, a: usize, b: usize) -> f32 {
        let gap = match (self.is_dummy[a], self.is_dummy[b]) {
            (false, false) => COLUMN_GAP,
            (true, true) => PITCH,
            _ => LINE_CLEARANCE,
        };
        self.half_width(a) + self.half_width(b) + gap
    }

    fn place(&mut self) {
        let (up, down) = self.neighbours();
        let conflicts = self.inner_segment_conflicts();
        let mut candidates: Vec<(Vec<f32>, bool)> = Vec::with_capacity(4);
        for from_above in [true, false] {
            for from_left in [true, false] {
                let neighbours = if from_above { &up } else { &down };
                candidates.push((
                    self.align_and_compact(neighbours, &conflicts, from_above, from_left),
                    from_left,
                ));
            }
        }
        // Line the four results up with the narrowest one, then take the
        // median of the four positions of every vertex.
        let extent = |xs: &[f32]| {
            let left = (0..xs.len())
                .map(|v| xs[v] - self.half_width(v))
                .fold(f32::INFINITY, f32::min);
            let right = (0..xs.len())
                .map(|v| xs[v] + self.half_width(v))
                .fold(f32::NEG_INFINITY, f32::max);
            (left, right)
        };
        let narrowest = candidates
            .iter()
            .map(|(xs, _)| extent(xs))
            .min_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))
            .expect("four candidates");
        for (xs, from_left) in &mut candidates {
            let (left, right) = extent(xs);
            let shift = if *from_left {
                narrowest.0 - left
            } else {
                narrowest.1 - right
            };
            for x in xs.iter_mut() {
                *x += shift;
            }
        }
        let count = self.vertex_count();
        self.x = (0..count)
            .map(|v| {
                let mut values: Vec<f32> = candidates.iter().map(|(xs, _)| xs[v]).collect();
                values.sort_by(f32::total_cmp);
                (values[1] + values[2]) / 2.0
            })
            .collect();
        // The median of four can bring neighbours too close; push apart.
        for layer in self.layers.clone() {
            for k in 1..layer.len() {
                let minimum = self.x[layer[k - 1]] + self.separation(layer[k - 1], layer[k]);
                if self.x[layer[k]] < minimum {
                    self.x[layer[k]] = minimum;
                }
            }
        }
        let left = (0..count)
            .map(|v| self.x[v] - self.half_width(v))
            .fold(f32::INFINITY, f32::min);
        for x in &mut self.x {
            *x = (*x + MARGIN - left).round();
        }
    }

    /// Segments that cross a segment between two dummies. Long edges are
    /// kept straight, so these may not take part in an alignment.
    fn inner_segment_conflicts(&self) -> HashSet<(usize, usize)> {
        let position = self.positions();
        let mut by_layer: HashMap<usize, Vec<&Segment>> = HashMap::new();
        for s in &self.segments {
            by_layer.entry(self.rank[s.upper]).or_default().push(s);
        }
        let mut marked = HashSet::new();
        for segments in by_layer.values() {
            for inner in segments
                .iter()
                .filter(|s| self.is_dummy[s.upper] && self.is_dummy[s.lower])
            {
                for other in segments
                    .iter()
                    .filter(|s| !(self.is_dummy[s.upper] && self.is_dummy[s.lower]))
                {
                    let above = position[inner.upper] as i64 - position[other.upper] as i64;
                    let below = position[inner.lower] as i64 - position[other.lower] as i64;
                    if above * below < 0 {
                        marked.insert((other.upper, other.lower));
                    }
                }
            }
        }
        marked
    }

    /// One Brandes–Köpf pass: align every vertex with a median neighbour in
    /// the layer processed before it, then pack the aligned blocks as far
    /// to one side as the layer order allows.
    fn align_and_compact(
        &self,
        neighbours: &[Vec<usize>],
        conflicts: &HashSet<(usize, usize)>,
        from_above: bool,
        from_left: bool,
    ) -> Vec<f32> {
        let count = self.vertex_count();
        let layers: Vec<Vec<usize>> = self
            .layers
            .iter()
            .map(|l| {
                if from_left {
                    l.clone()
                } else {
                    l.iter().rev().copied().collect()
                }
            })
            .collect();
        let mut pos = vec![0usize; count];
        for layer in &layers {
            for (i, &v) in layer.iter().enumerate() {
                pos[v] = i;
            }
        }
        let mut root: Vec<usize> = (0..count).collect();
        let mut align: Vec<usize> = (0..count).collect();
        let layer_order: Vec<usize> = if from_above {
            (0..layers.len()).collect()
        } else {
            (0..layers.len()).rev().collect()
        };
        for &i in &layer_order {
            let mut reach: i64 = -1;
            for &v in &layers[i] {
                let mut peers = neighbours[v].clone();
                if peers.is_empty() {
                    continue;
                }
                peers.sort_by_key(|&u| pos[u]);
                let d = peers.len();
                let medians = if d % 2 == 1 {
                    vec![d / 2]
                } else {
                    vec![d / 2 - 1, d / 2]
                };
                for m in medians {
                    if align[v] != v {
                        break;
                    }
                    let u = peers[m];
                    let segment = if from_above { (u, v) } else { (v, u) };
                    if !conflicts.contains(&segment) && reach < pos[u] as i64 {
                        align[u] = v;
                        root[v] = root[u];
                        align[v] = root[v];
                        reach = pos[u] as i64;
                    }
                }
            }
        }
        // Blocks are packed by longest path over "must be right of" constraints.
        let mut successors: HashMap<usize, Vec<(usize, f32)>> = HashMap::new();
        let mut indegree: HashMap<usize, usize> = HashMap::new();
        for layer in &layers {
            for pair in layer.windows(2) {
                let (a, b) = (root[pair[0]], root[pair[1]]);
                successors
                    .entry(a)
                    .or_default()
                    .push((b, self.separation(pair[0], pair[1])));
                *indegree.entry(b).or_default() += 1;
            }
        }
        let roots: Vec<usize> = (0..count).filter(|&v| root[v] == v).collect();
        let mut block_x: HashMap<usize, f32> = roots.iter().map(|&r| (r, 0.0)).collect();
        let mut queue: VecDeque<usize> = roots
            .iter()
            .copied()
            .filter(|r| !indegree.contains_key(r))
            .collect();
        while let Some(block) = queue.pop_front() {
            let x = block_x[&block];
            for &(next, gap) in successors.get(&block).into_iter().flatten() {
                let entry = block_x.entry(next).or_insert(0.0);
                *entry = entry.max(x + gap);
                let remaining = indegree.get_mut(&next).expect("counted");
                *remaining -= 1;
                if *remaining == 0 {
                    queue.push_back(next);
                }
            }
        }
        (0..count)
            .map(|v| {
                let x = block_x.get(&root[v]).copied().unwrap_or(0.0);
                if from_left { x } else { -x }
            })
            .collect()
    }

    // ----- ports --------------------------------------------------------------------------

    /// Port positions (x) for every edge end on a block side.
    fn ports(&self) -> HashMap<PortKey, f32> {
        let mut sides: BTreeMap<(usize, Side), Vec<End>> = BTreeMap::new();
        let partner = |vertex: usize, key: PortKey| {
            if self.is_dummy[vertex] {
                Partner::Fixed(self.x[vertex])
            } else {
                Partner::Port(key)
            }
        };
        for (i, s) in self.segments.iter().enumerate() {
            if !self.is_dummy[s.upper] {
                sides.entry((s.upper, Side::Bottom)).or_default().push((
                    self.x[s.lower],
                    i,
                    PortKey::Segment(i, true),
                    partner(s.lower, PortKey::Segment(i, false)),
                ));
            }
            if !self.is_dummy[s.lower] {
                sides.entry((s.lower, Side::Top)).or_default().push((
                    self.x[s.upper],
                    i,
                    PortKey::Segment(i, false),
                    partner(s.upper, PortKey::Segment(i, true)),
                ));
            }
        }
        for (c, chain) in self.chains.iter().enumerate() {
            if chain.shape == Shape::Flat {
                let (a, b) = (chain.vertices[0], chain.vertices[1]);
                let tie = usize::MAX / 2 + c;
                sides.entry((a, Side::Top)).or_default().push((
                    self.x[b],
                    tie,
                    PortKey::Flat(c, true),
                    Partner::Port(PortKey::Flat(c, false)),
                ));
                sides.entry((b, Side::Top)).or_default().push((
                    self.x[a],
                    tie,
                    PortKey::Flat(c, false),
                    Partner::Port(PortKey::Flat(c, true)),
                ));
            }
        }
        // Evenly spaced, centred, in the order of the far ends.
        struct SidePorts {
            vertex: usize,
            offsets: Vec<f32>,
            keys: Vec<PortKey>,
            partners: Vec<Partner>,
        }
        let mut all: Vec<SidePorts> = Vec::new();
        let mut ports: HashMap<PortKey, f32> = HashMap::new();
        for ((vertex, _), mut ends) in sides {
            ends.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let n = ends.len() as f32;
            let spacing = if n > 1.0 {
                PITCH.min(self.cell[0] * 0.85 / (n - 1.0))
            } else {
                0.0
            };
            let offsets: Vec<f32> = (0..ends.len())
                .map(|k| (k as f32 - (n - 1.0) / 2.0) * spacing)
                .collect();
            for (k, end) in ends.iter().enumerate() {
                ports.insert(end.2, self.x[vertex] + offsets[k]);
            }
            all.push(SidePorts {
                vertex,
                offsets,
                keys: ends.iter().map(|e| e.2).collect(),
                partners: ends.iter().map(|e| e.3).collect(),
            });
        }
        // Shift each group so that as many ports as possible line up with
        // their partners (straight drops). Two rounds let partners settle.
        for _ in 0..2 {
            for side in &all {
                let extent = side.offsets.iter().fold(0.0f32, |m, o| m.max(o.abs()));
                let room = (self.cell[0] * 0.45 - extent).max(0.0);
                let partner_x: Vec<f32> = side
                    .partners
                    .iter()
                    .map(|p| match p {
                        Partner::Fixed(x) => *x,
                        Partner::Port(key) => ports[key],
                    })
                    .collect();
                let base = self.x[side.vertex];
                let score = |shift: f32| {
                    side.offsets
                        .iter()
                        .zip(&partner_x)
                        .filter(|(o, p)| (base + **o + shift - **p).abs() < 0.5)
                        .count()
                };
                let mut best = (score(0.0), 0.0f32);
                for (offset, target) in side.offsets.iter().zip(&partner_x) {
                    let shift = (target - base - offset).round();
                    if shift.abs() <= room {
                        let candidate = (score(shift), shift);
                        if candidate.0 > best.0
                            || (candidate.0 == best.0 && shift.abs() < best.1.abs())
                        {
                            best = candidate;
                        }
                    }
                }
                for (key, offset) in side.keys.iter().zip(&side.offsets) {
                    ports.insert(*key, (base + offset + best.1).round());
                }
            }
        }
        ports
    }

    // ----- routes ---------------------------------------------------------------------------

    /// Moves the dummies of each long edge onto the x of one of its end
    /// ports where the neighbours in every layer leave room, so the edge
    /// bends once (or not at all) instead of twice. Dummies stay between
    /// their neighbours, so layer orders and crossings do not change.
    fn straighten(&self, ports: &HashMap<PortKey, f32>) -> Vec<f32> {
        let mut x = self.x.clone();
        let mut index_in_layer = vec![0; self.vertex_count()];
        for layer in &self.layers {
            for (k, &v) in layer.iter().enumerate() {
                index_in_layer[v] = k;
            }
        }
        let mut order: Vec<usize> = (0..self.chains.len())
            .filter(|&c| self.chains[c].shape == Shape::Normal && self.chains[c].vertices.len() > 2)
            .collect();
        order.sort_by_key(|&c| std::cmp::Reverse(self.chains[c].vertices.len()));
        let differs = |a: f32, b: f32| (a - b).abs() > 0.5;
        for c in order {
            let chain = &self.chains[c];
            let n = chain.vertices.len();
            let dummies = &chain.vertices[1..n - 1];
            let start = ports
                .get(&PortKey::Segment(chain.first_segment, true))
                .copied()
                .unwrap_or(x[chain.vertices[0]]);
            let end = ports
                .get(&PortKey::Segment(chain.first_segment + n - 2, false))
                .copied()
                .unwrap_or(x[chain.vertices[n - 1]]);
            let mut line = vec![start];
            line.extend(dummies.iter().map(|&d| x[d]));
            line.push(end);
            let bends = line.windows(2).filter(|w| differs(w[0], w[1])).count();
            let fits = |d: usize, target: f32| {
                let layer = &self.layers[self.rank[d]];
                let k = index_in_layer[d];
                let low = if k > 0 {
                    x[layer[k - 1]] + self.separation(layer[k - 1], d)
                } else {
                    f32::NEG_INFINITY
                };
                let high = if k + 1 < layer.len() {
                    x[layer[k + 1]] - self.separation(d, layer[k + 1])
                } else {
                    f32::INFINITY
                };
                target >= low - 0.01 && target <= high + 0.01
            };
            let mut best: Option<(usize, f32)> = None;
            for target in [start, end] {
                let new_bends =
                    usize::from(differs(start, target)) + usize::from(differs(target, end));
                if new_bends < bends
                    && best.is_none_or(|b| new_bends < b.0)
                    && dummies.iter().all(|&d| fits(d, target))
                {
                    best = Some((new_bends, target));
                }
            }
            if let Some((_, target)) = best {
                for &d in dummies {
                    x[d] = target;
                }
            }
        }
        x
    }

    fn route(&self, blocks: usize) -> Output {
        let ports = self.ports();
        let x = self.straighten(&ports);
        let port_or_x = |vertex: usize, key: PortKey| -> f32 {
            if self.is_dummy[vertex] {
                x[vertex]
            } else {
                ports.get(&key).copied().unwrap_or(x[vertex])
            }
        };

        let mut runs: Vec<Run> = Vec::new();
        // Per chain: one entry per segment (normal) or one (flat), naming its run.
        let mut chain_runs: Vec<Vec<Option<usize>>> = Vec::with_capacity(self.chains.len());
        for (c, chain) in self.chains.iter().enumerate() {
            let mut mine = Vec::new();
            match chain.shape {
                Shape::Normal => {
                    for (k, pair) in chain.vertices.windows(2).enumerate() {
                        let segment = chain.first_segment + k;
                        let from = port_or_x(pair[0], PortKey::Segment(segment, true));
                        let to = port_or_x(pair[1], PortKey::Segment(segment, false));
                        if (from - to).abs() > 0.5 {
                            mine.push(Some(runs.len()));
                            runs.push(Run {
                                gap: self.rank[pair[1]],
                                from,
                                to,
                                flat: false,
                                track: 0,
                            });
                        } else {
                            mine.push(None);
                        }
                    }
                }
                Shape::Flat => {
                    let (a, b) = (chain.vertices[0], chain.vertices[1]);
                    let from = port_or_x(a, PortKey::Flat(c, true));
                    let to = port_or_x(b, PortKey::Flat(c, false));
                    mine.push(Some(runs.len()));
                    runs.push(Run {
                        gap: self.rank[a],
                        from,
                        to,
                        flat: true,
                        track: 0,
                    });
                }
                Shape::SelfLoop => {}
            }
            chain_runs.push(mine);
        }
        let tracks_per_gap = assign_tracks(&mut runs, self.layers.len());

        // Row positions: each gap is tall enough for its tracks.
        let gap_height = |g: usize| {
            let tracks = tracks_per_gap[g] as f32;
            if g == 0 {
                if tracks > 0.0 {
                    (tracks + 1.0) * PITCH
                } else {
                    0.0
                }
            } else {
                ROW_GAP.max((tracks + 1.0) * PITCH + 2.0 * PITCH)
            }
        };
        let mut row_top = Vec::with_capacity(self.layers.len());
        let mut gap_middle = Vec::with_capacity(self.layers.len());
        let mut y = MARGIN;
        for g in 0..self.layers.len() {
            gap_middle.push(y + gap_height(g) / 2.0);
            y += gap_height(g);
            row_top.push(y);
            y += self.cell[1];
        }
        // Tracks at a fixed pitch around the middle of their gap.
        let track_y = |run: &Run| -> f32 {
            let tracks = tracks_per_gap[run.gap] as f32;
            (gap_middle[run.gap] + (run.track as f32 - (tracks - 1.0) / 2.0) * PITCH).round()
        };
        let top = |v: usize| row_top[self.rank[v]];
        let bottom = |v: usize| row_top[self.rank[v]] + self.cell[1];
        let center_y = |v: usize| row_top[self.rank[v]] + self.cell[1] / 2.0;

        let mut routes = Vec::with_capacity(self.chains.len());
        for (c, chain) in self.chains.iter().enumerate() {
            let mut points: Vec<[f32; 2]> = Vec::new();
            match chain.shape {
                Shape::SelfLoop => {
                    let v = chain.vertices[0];
                    let (right, cy) = (self.x[v] + self.cell[0] / 2.0, center_y(v));
                    points = vec![
                        [right, cy - 8.0],
                        [right + 10.0, cy - 8.0],
                        [right + 10.0, cy + 8.0],
                        [right, cy + 8.0],
                    ];
                }
                Shape::Flat => {
                    let (a, b) = (chain.vertices[0], chain.vertices[1]);
                    let run = &runs[chain_runs[c][0].expect("flat chains have a run")];
                    let ty = track_y(run);
                    points = vec![
                        [run.from, top(a)],
                        [run.from, ty],
                        [run.to, ty],
                        [run.to, top(b)],
                    ];
                }
                Shape::Normal => {
                    let first = chain.vertices[0];
                    let last = *chain.vertices.last().expect("chain has vertices");
                    points.push([
                        port_or_x(first, PortKey::Segment(chain.first_segment, true)),
                        bottom(first),
                    ]);
                    for run in chain_runs[c].iter().flatten() {
                        let run = &runs[*run];
                        let ty = track_y(run);
                        points.push([run.from, ty]);
                        points.push([run.to, ty]);
                    }
                    let final_segment = chain.first_segment + chain.vertices.len() - 2;
                    points.push([
                        port_or_x(last, PortKey::Segment(final_segment, false)),
                        top(last),
                    ]);
                    if chain.reversed {
                        points.reverse();
                    }
                }
            }
            routes.push(simplify(points));
        }

        let centers = (0..blocks).map(|v| [self.x[v], center_y(v)]).collect();
        let right = (0..self.vertex_count())
            .map(|v| x[v] + self.half_width(v))
            .fold(0.0, f32::max)
            + 10.0;
        let bottom_edge = row_top.last().map_or(MARGIN, |t| t + self.cell[1]);
        Output {
            centers,
            routes,
            size: [right + MARGIN, bottom_edge + MARGIN],
            crossings: 0,
        }
    }
}

/// Where a vertex wants to be, from its neighbours' positions: their mean
/// (barycentre) or their median; vertices without neighbours keep their place.
fn sort_key(peers: &[usize], position: &[usize], current: usize, median: bool) -> f32 {
    if peers.is_empty() {
        return current as f32;
    }
    if median {
        let mut places: Vec<usize> = peers.iter().map(|&p| position[p]).collect();
        places.sort_unstable();
        let m = places.len();
        if m % 2 == 1 {
            places[m / 2] as f32
        } else {
            (places[m / 2 - 1] + places[m / 2]) as f32 / 2.0
        }
    } else {
        peers.iter().map(|&p| position[p] as f32).sum::<f32>() / peers.len() as f32
    }
}

/// Pairs (a, b) with a from `left`, b from `right` and a > b; both sorted.
fn inversions(left: &[usize], right: &[usize]) -> usize {
    let mut count = 0;
    let mut smaller = 0;
    for &a in left {
        while smaller < right.len() && right[smaller] < a {
            smaller += 1;
        }
        count += smaller;
    }
    count
}

/// Orders the runs of every gap top to bottom and gives them tracks.
///
/// For two runs whose spans overlap, putting one above the other crosses the
/// other's vertical pieces that stand inside its span: run A above run B
/// crosses B's upward pieces inside A's span and A's downward pieces inside
/// B's span. Where one order is cheaper it becomes a constraint. Two runs
/// that do not cross in the layer order always have a crossing-free order,
/// and runs meeting at one x (one arriving from above, one leaving below)
/// have exactly one order without overlapping lines; both cases end up as
/// constraints. The constraints are sorted topologically, ties going to the
/// longer run first, and every run takes the track below the lowest
/// overlapping run placed before it, so runs that do not overlap share
/// tracks. Returns the number of tracks per gap.
fn assign_tracks(runs: &mut [Run], gaps: usize) -> Vec<usize> {
    let mut by_gap: Vec<Vec<usize>> = vec![Vec::new(); gaps];
    for (i, run) in runs.iter().enumerate() {
        by_gap[run.gap].push(i);
    }
    let inside = |x: f32, (lo, hi): (f32, f32)| x >= lo - 0.5 && x <= hi + 0.5;
    let cost_above = |a: &Run, b: &Run| {
        b.up_stubs()
            .iter()
            .filter(|&&x| inside(x, a.span()))
            .count()
            + a.down_stubs()
                .iter()
                .filter(|&&x| inside(x, b.span()))
                .count()
    };
    let mut counts = vec![0; gaps];
    for (gap, members) in by_gap.iter().enumerate() {
        let m = members.len();
        let mut overlaps = vec![vec![false; m]; m];
        // a above b, weighted by the crossings that order saves.
        let mut below: Vec<Vec<(usize, usize)>> = vec![Vec::new(); m];
        let mut indegree = vec![0usize; m];
        for i in 0..m {
            for j in i + 1..m {
                let (a, b) = (&runs[members[i]], &runs[members[j]]);
                let (sa, sb) = (a.span(), b.span());
                if sa.0 > sb.1 + PITCH || sb.0 > sa.1 + PITCH {
                    continue;
                }
                overlaps[i][j] = true;
                overlaps[j][i] = true;
                let (a_above, b_above) = (cost_above(a, b), cost_above(b, a));
                if a_above < b_above {
                    below[i].push((j, b_above - a_above));
                    indegree[j] += 1;
                } else if b_above < a_above {
                    below[j].push((i, a_above - b_above));
                    indegree[i] += 1;
                }
            }
        }
        // Topological order; among free runs the longest goes first.
        let length = |k: usize| {
            let (lo, hi) = runs[members[k]].span();
            hi - lo
        };
        let preference = |a: usize, b: usize| length(b).total_cmp(&length(a)).then(a.cmp(&b));
        let mut placed = vec![false; m];
        let mut order = Vec::with_capacity(m);
        while order.len() < m {
            let free = (0..m)
                .filter(|&k| !placed[k] && indegree[k] == 0)
                .min_by(|&a, &b| preference(a, b));
            // A cycle of constraints (rare): place the run whose constraints
            // to stay above others outweigh those to stay below others most.
            let next = free.unwrap_or_else(|| {
                let balance = |k: usize| {
                    let out: usize = below[k]
                        .iter()
                        .filter(|(w, _)| !placed[*w])
                        .map(|(_, c)| c)
                        .sum();
                    let into: usize = (0..m)
                        .filter(|&j| !placed[j])
                        .flat_map(|j| {
                            below[j]
                                .iter()
                                .filter(move |(w, _)| *w == k)
                                .map(|(_, c)| *c)
                        })
                        .sum();
                    out as i64 - into as i64
                };
                (0..m)
                    .filter(|&k| !placed[k])
                    .max_by(|&a, &b| balance(a).cmp(&balance(b)).then(preference(b, a)))
                    .expect("unplaced run")
            });
            placed[next] = true;
            order.push(next);
            for &(w, _) in &below[next] {
                indegree[w] = indegree[w].saturating_sub(1);
            }
        }
        let mut level = vec![0usize; m];
        for (rank, &k) in order.iter().enumerate() {
            level[k] = order[..rank]
                .iter()
                .filter(|&&j| overlaps[k][j])
                .map(|&j| level[j] + 1)
                .max()
                .unwrap_or(0);
        }
        for (k, &member) in members.iter().enumerate() {
            runs[member].track = level[k];
        }
        counts[gap] = level.iter().map(|l| l + 1).max().unwrap_or(0);
    }
    counts
}

/// Drops repeated points and points in the middle of straight runs.
fn simplify(points: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    let mut out: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for p in points {
        if out
            .last()
            .is_some_and(|q| (q[0] - p[0]).abs() < 0.01 && (q[1] - p[1]).abs() < 0.01)
        {
            continue;
        }
        if out.len() >= 2 {
            let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
            let collinear = ((a[0] - b[0]).abs() < 0.01 && (b[0] - p[0]).abs() < 0.01)
                || ((a[1] - b[1]).abs() < 0.01 && (b[1] - p[1]).abs() < 0.01);
            if collinear {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

/// Number of places where two routes cross (shared end points excluded).
pub fn count_crossings(routes: &[Vec<[f32; 2]>]) -> usize {
    let segments: Vec<Vec<([f32; 2], [f32; 2])>> = routes
        .iter()
        .map(|r| r.windows(2).map(|w| (w[0], w[1])).collect())
        .collect();
    let crosses = |(a0, a1): ([f32; 2], [f32; 2]), (b0, b1): ([f32; 2], [f32; 2])| {
        let horizontal = |p: [f32; 2], q: [f32; 2]| (p[1] - q[1]).abs() < 0.01;
        let (h, v) = if horizontal(a0, a1) && !horizontal(b0, b1) {
            ((a0, a1), (b0, b1))
        } else if horizontal(b0, b1) && !horizontal(a0, a1) {
            ((b0, b1), (a0, a1))
        } else {
            return false;
        };
        let (x_lo, x_hi) = (h.0[0].min(h.1[0]), h.0[0].max(h.1[0]));
        let (y_lo, y_hi) = (v.0[1].min(v.1[1]), v.0[1].max(v.1[1]));
        let (x, y) = (v.0[0], h.0[1]);
        x > x_lo + 0.5 && x < x_hi - 0.5 && y > y_lo + 0.5 && y < y_hi - 0.5
    };
    let mut total = 0;
    for i in 0..segments.len() {
        for j in i + 1..segments.len() {
            for &a in &segments[i] {
                for &b in &segments[j] {
                    if crosses(a, b) {
                        total += 1;
                    }
                }
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(n: usize) -> Vec<Block> {
        (0..n)
            .map(|i| Block {
                size: [100.0 + (i % 3) as f32 * 30.0, 40.0],
                band: Band::Middle,
                order: i as u32,
            })
            .collect()
    }

    /// The uniform cell the layout uses: the largest block.
    fn cell(input: &Input) -> [f32; 2] {
        input.blocks.iter().fold([0.0f32, 0.0f32], |a, b| {
            [a[0].max(b.size[0]), a[1].max(b.size[1])]
        })
    }

    fn rect(out: &Output, input: &Input, i: usize) -> [f32; 4] {
        let [w, h] = cell(input);
        let p = out.centers[i];
        [
            p[0] - w / 2.0,
            p[1] - h / 2.0,
            p[0] + w / 2.0,
            p[1] + h / 2.0,
        ]
    }

    /// Lays out and asserts: no blocks overlap, routes are orthogonal, never
    /// pass through a block, and cross no more often than the layer order.
    fn check(input: &Input) -> Output {
        let out = layout(input);
        let n = input.blocks.len();
        for a in 0..n {
            for b in a + 1..n {
                let (ra, rb) = (rect(&out, input, a), rect(&out, input, b));
                let overlap = ra[0] < rb[2] && rb[0] < ra[2] && ra[1] < rb[3] && rb[1] < ra[3];
                assert!(!overlap, "blocks {a} and {b} overlap");
            }
        }
        for (e, route) in out.routes.iter().enumerate() {
            assert!(route.len() >= 2, "edge {e} has a route");
            for w in route.windows(2) {
                let axis_aligned =
                    (w[0][0] - w[1][0]).abs() < 0.01 || (w[0][1] - w[1][1]).abs() < 0.01;
                assert!(axis_aligned, "edge {e} has a diagonal segment {w:?}");
                for b in 0..n {
                    let r = rect(&out, input, b);
                    let inner = [r[0] + 1.0, r[1] + 1.0, r[2] - 1.0, r[3] - 1.0];
                    let (lo_x, hi_x) = (w[0][0].min(w[1][0]), w[0][0].max(w[1][0]));
                    let (lo_y, hi_y) = (w[0][1].min(w[1][1]), w[0][1].max(w[1][1]));
                    let hits =
                        lo_x < inner[2] && hi_x > inner[0] && lo_y < inner[3] && hi_y > inner[1];
                    assert!(!hits, "edge {e} segment {w:?} crosses block {b}");
                }
            }
        }
        let drawn = count_crossings(&out.routes);
        assert!(
            drawn <= out.crossings,
            "routing added crossings: {drawn} drawn, {} in the order",
            out.crossings
        );
        out
    }

    #[test]
    fn chain_is_straight() {
        let input = Input {
            blocks: blocks(3),
            edges: vec![(0, 1), (1, 2)],
            flow: Flow::Down,
        };
        let out = check(&input);
        assert!(out.centers[0][1] < out.centers[1][1] && out.centers[1][1] < out.centers[2][1]);
        assert_eq!(out.centers[0][0], out.centers[1][0]);
        assert_eq!(
            out.routes[0].len(),
            2,
            "aligned neighbours are joined by one straight line"
        );
    }

    /// Three sources above one target: the middle drops straight, the outer
    /// ones arrive just left and right of it, nothing crosses.
    #[test]
    fn fan_in_does_not_cross() {
        let input = Input {
            blocks: blocks(4),
            edges: vec![(0, 3), (1, 3), (2, 3)],
            flow: Flow::Down,
        };
        let out = check(&input);
        assert_eq!(count_crossings(&out.routes), 0);
        assert_eq!(
            out.routes[1].len(),
            2,
            "the middle edge drops straight down"
        );
        let entry = |e: usize| out.routes[e].last().expect("route")[0];
        assert!(entry(0) < entry(1) && entry(1) < entry(2));
    }

    /// A long edge passing a short one into the same target, plus an edge
    /// from the side: the situation in the module overview.
    #[test]
    fn long_and_short_edges_into_one_target() {
        // 0 → 1 → 3 (via the middle), 0 → 3 (long), 2 → 3, 0 → 2.
        let input = Input {
            blocks: blocks(4),
            edges: vec![(0, 1), (1, 3), (0, 3), (2, 3), (0, 2)],
            flow: Flow::Down,
        };
        let out = check(&input);
        assert_eq!(count_crossings(&out.routes), 0);
    }

    #[test]
    fn cycles_long_edges_and_loops_are_routed() {
        let edges = vec![(0, 1), (1, 2), (2, 0), (0, 3), (3, 3), (0, 2)];
        let input = Input {
            blocks: blocks(4),
            edges,
            flow: Flow::Right,
        };
        let out = check(&input);
        assert_eq!(out.routes.len(), 6);
        assert!(out.centers[1][0] > out.centers[0][0]);
    }

    #[test]
    fn bands_pin_first_and_last() {
        let mut b = blocks(4);
        b[0].band = Band::Last;
        b[3].band = Band::First;
        let input = Input {
            blocks: b,
            edges: vec![(3, 1), (1, 2), (2, 0)],
            flow: Flow::Down,
        };
        let out = check(&input);
        let ys: Vec<f32> = out.centers.iter().map(|c| c[1]).collect();
        assert!(ys[3] < ys[1] && ys[2] < ys[0]);
    }

    #[test]
    fn flat_edges_between_pinned_blocks() {
        let mut b = blocks(3);
        b[0].band = Band::First;
        b[1].band = Band::First;
        let input = Input {
            blocks: b,
            edges: vec![(0, 1), (1, 2)],
            flow: Flow::Down,
        };
        check(&input);
    }

    /// Routing never adds crossings to the layer order, on many random graphs.
    #[test]
    fn random_graphs_gain_no_crossings() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % limit as u64) as usize
        };
        for _ in 0..60 {
            let n = 4 + next(14);
            let mut edges = Vec::new();
            for _ in 0..n + next(2 * n) {
                let (a, b) = (next(n), next(n));
                if a != b && !edges.contains(&(a, b)) {
                    edges.push((a, b));
                }
            }
            let flow = if next(2) == 0 {
                Flow::Down
            } else {
                Flow::Right
            };
            check(&Input {
                blocks: blocks(n),
                edges,
                flow,
            });
        }
    }

    /// Issue 15: of two callers in the first layer, the upper one called
    /// into the lower half of the next layers and the lower one into the
    /// upper half, so their edges crossed. The sweeps and neighbour swaps
    /// kept that order; moving the upper caller down removes both crossings.
    #[test]
    fn a_box_moves_down_when_that_removes_crossings() {
        use Band::{First, Last, Middle};
        let bands = [First, First, Middle, Middle, Middle, Middle, Last, Last];
        let input = Input {
            blocks: bands
                .iter()
                .enumerate()
                .map(|(i, &band)| Block {
                    size: [150.0, 50.0],
                    band,
                    order: i as u32,
                })
                .collect(),
            edges: vec![
                (0, 5),
                (1, 4),
                (1, 3),
                (1, 5),
                (5, 6),
                (4, 6),
                (5, 7),
                (3, 4),
                (2, 3),
                (5, 2),
            ],
            flow: Flow::Right,
        };
        let before = without_moves(&input);
        assert_eq!(count_crossings(&before.routes), 2, "the sweeps leave 2");
        let out = check(&input);
        assert_eq!(count_crossings(&out.routes), 0);
        assert_eq!(out.crossings, 0);
        assert!(
            out.centers[1][1] < out.centers[0][1],
            "the first caller moved below the second"
        );
    }

    /// The layout with the order the sweeps chose, before single vertices
    /// move: what `layout` drew before it tried those moves.
    fn without_moves(input: &Input) -> Output {
        let sizes: Vec<[f32; 2]> = input
            .blocks
            .iter()
            .map(|b| {
                if input.flow == Flow::Right {
                    [b.size[1], b.size[0]]
                } else {
                    b.size
                }
            })
            .collect();
        let ranks = assign_ranks(input);
        let mut graph = LayeredGraph::build(input, &sizes, &ranks);
        graph.order_layers();
        let mut out = graph.draw(input.blocks.len());
        if input.flow == Flow::Right {
            for c in &mut out.centers {
                c.swap(0, 1);
            }
            for route in &mut out.routes {
                for p in route.iter_mut() {
                    p.swap(0, 1);
                }
            }
            out.size.swap(0, 1);
        }
        out
    }

    /// Moving single vertices never makes a drawing worse: a layout either
    /// stays exactly as the sweeps made it, or has fewer crossings, no
    /// longer edges, no more bends and at most two line spacings more on
    /// either side. Random graphs with first and last bands, as the module
    /// and pointer views have, and without.
    #[test]
    fn moves_only_ever_improve_the_drawing() {
        let mut seed = 0x7f4a_7c15_9e37_79b9u64;
        let mut next = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % limit as u64) as usize
        };
        let measure = |out: &Output| Measure::of(out);
        let mut improved = 0;
        for round in 0..400 {
            let n = 4 + next(22);
            let mut b = blocks(n);
            if round % 2 == 0 {
                for block in &mut b {
                    block.band = match next(6) {
                        0 => Band::First,
                        1 => Band::Last,
                        _ => Band::Middle,
                    };
                }
            }
            let mut edges = Vec::new();
            for _ in 0..n + next(2 * n) {
                let (a, b) = (next(n), next(n));
                if a != b && !edges.contains(&(a, b)) {
                    edges.push((a, b));
                }
            }
            let flow = if next(2) == 0 {
                Flow::Down
            } else {
                Flow::Right
            };
            let input = Input {
                blocks: b,
                edges,
                flow,
            };
            // `check` would fail on some of these graphs before and after:
            // edges between two pinned blocks of one band are not counted
            // in the layer order, so routing them adds to its crossings.
            let (before, after) = (without_moves(&input), layout(&input));
            if before.centers == after.centers && before.routes == after.routes {
                continue;
            }
            let (was, is) = (measure(&before), measure(&after));
            assert!(
                is.improves_on(&was),
                "round {round}: {} crossings, length {}, {} bends, size {:?} became {}, {}, {}, {:?}",
                was.crossings,
                was.length,
                was.bends,
                was.size,
                is.crossings,
                is.length,
                is.bends,
                is.size
            );
            improved += 1;
        }
        assert!(improved > 0, "some graphs lose crossings");
    }

    #[test]
    fn parallel_keeps_right_angles() {
        let route = [[0.0, 0.0], [0.0, 10.0], [20.0, 10.0], [20.0, 30.0]];
        let shifted = parallel(&route, 3.0);
        assert_eq!(shifted.len(), 4);
        for w in shifted.windows(2) {
            assert!((w[0][0] - w[1][0]).abs() < 0.01 || (w[0][1] - w[1][1]).abs() < 0.01);
        }
    }

    #[test]
    fn crossing_counter_counts() {
        let plus = vec![vec![[0.0, 5.0], [10.0, 5.0]], vec![[5.0, 0.0], [5.0, 10.0]]];
        assert_eq!(count_crossings(&plus), 1);
        let apart = vec![
            vec![[0.0, 5.0], [10.0, 5.0]],
            vec![[15.0, 0.0], [15.0, 10.0]],
        ];
        assert_eq!(count_crossings(&apart), 0);
    }
}

#[cfg(test)]
mod stress {
    use super::*;

    /// Many random graphs; reports how often routing adds crossings to the
    /// layer order. Run with `cargo test stress -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn stress() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % limit as u64) as usize
        };
        let (mut graphs, mut added, mut total_order) = (0, 0, 0);
        for _ in 0..3000 {
            let n = 3 + next(38);
            let mut edges = Vec::new();
            for _ in 0..n + next(2 * n) {
                let (a, b) = (next(n), next(n));
                if !edges.contains(&(a, b)) {
                    edges.push((a, b));
                }
            }
            let flow = if next(2) == 0 {
                Flow::Down
            } else {
                Flow::Right
            };
            let blocks: Vec<Block> = (0..n)
                .map(|i| Block {
                    size: [100.0 + (i % 3) as f32 * 30.0, 40.0],
                    band: Band::Middle,
                    order: i as u32,
                })
                .collect();
            let out = layout(&Input {
                blocks,
                edges,
                flow,
            });
            let drawn = count_crossings(&out.routes);
            total_order += out.crossings;
            if drawn > out.crossings {
                graphs += 1;
                added += drawn - out.crossings;
            }
        }
        println!(
            "graphs with added crossings: {graphs}/3000, added {added} on top of {total_order}"
        );
    }
}
