//! A small inclusion-based points-to solver.
//!
//! The problem is a directed graph of *nodes* (places that hold values) and
//! a set of *values* (here: functions). Seeds put a value into a node, edges
//! say "everything in `from` also flows into `to`". The solver computes, for
//! every node, the set of values that can reach it.
//!
//! *Dispatches* model calls through a node: whenever a new value `v` reaches
//! a dispatch's trigger node, the dispatch's arguments start flowing into
//! `v`'s parameter nodes, and `v`'s return node starts flowing into the
//! dispatch's result node. This is how an indirect call learns its targets
//! and, at the same time, passes callbacks on to them.
//!
//! The module knows nothing about C++; nodes and values are plain indices.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

pub type Node = usize;
pub type Value = usize;

/// Something passed as an argument: a constant value or a node's contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operand {
    Value(Value),
    Node(Node),
}

#[derive(Debug, Clone, Default)]
pub struct Dispatch {
    /// Values arriving here are the call's targets.
    pub trigger: Node,
    /// Operands per argument position.
    pub arguments: Vec<Vec<Operand>>,
    /// Receives the targets' return values.
    pub result: Option<Node>,
    /// Also treat the `expansions` of each target as targets (virtual
    /// overrides of a member function pointer, for instance).
    pub expand: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Problem {
    pub node_count: usize,
    pub seeds: Vec<(Node, Value)>,
    pub edges: Vec<(Node, Node)>,
    pub dispatches: Vec<Dispatch>,
    /// Parameter node of (value, argument index), if the value has one.
    pub parameters: HashMap<(Value, usize), Node>,
    /// Return node of a value, if it has one.
    pub returns: HashMap<Value, Node>,
    /// Extra targets implied by a target (used when `Dispatch::expand`).
    pub expansions: HashMap<Value, Vec<Value>>,
}

#[derive(Debug, Clone, Default)]
pub struct Solution {
    /// Values per node.
    pub values: Vec<BTreeSet<Value>>,
    /// Every edge, including those added by dispatches, deduplicated.
    pub edges: Vec<(Node, Node)>,
    /// Seeds added by dispatches (constant arguments reaching parameters).
    pub dispatch_seeds: Vec<(Node, Value)>,
    /// Targets per dispatch, in the order of `Problem::dispatches`.
    pub targets: Vec<BTreeSet<Value>>,
}

pub fn solve(problem: &Problem) -> Solution {
    Solver::new(problem).run()
}

struct Solver<'p> {
    problem: &'p Problem,
    values: Vec<BTreeSet<Value>>,
    successors: Vec<Vec<Node>>,
    edge_set: HashSet<(Node, Node)>,
    edges: Vec<(Node, Node)>,
    dispatch_seeds: Vec<(Node, Value)>,
    dispatches_by_trigger: HashMap<Node, Vec<usize>>,
    handled: HashSet<(usize, Value)>,
    targets: Vec<BTreeSet<Value>>,
    pending: VecDeque<(Node, Value)>,
}

impl<'p> Solver<'p> {
    fn new(problem: &'p Problem) -> Self {
        let mut dispatches_by_trigger: HashMap<Node, Vec<usize>> = HashMap::new();
        for (index, dispatch) in problem.dispatches.iter().enumerate() {
            dispatches_by_trigger
                .entry(dispatch.trigger)
                .or_default()
                .push(index);
        }
        Solver {
            problem,
            values: vec![BTreeSet::new(); problem.node_count],
            successors: vec![Vec::new(); problem.node_count],
            edge_set: HashSet::new(),
            edges: Vec::new(),
            dispatch_seeds: Vec::new(),
            dispatches_by_trigger,
            handled: HashSet::new(),
            targets: vec![BTreeSet::new(); problem.dispatches.len()],
            pending: VecDeque::new(),
        }
    }

    fn run(mut self) -> Solution {
        for &(from, to) in &self.problem.edges {
            self.add_edge(from, to);
        }
        for &(node, value) in &self.problem.seeds {
            self.add_value(node, value);
        }
        while let Some((node, value)) = self.pending.pop_front() {
            // Adding a value adds no successor, so the list stays as it is.
            for i in 0..self.successors[node].len() {
                let next = self.successors[node][i];
                self.add_value(next, value);
            }
            let count = self.dispatches_by_trigger.get(&node).map_or(0, Vec::len);
            for i in 0..count {
                let dispatch = self.dispatches_by_trigger[&node][i];
                self.dispatch(dispatch, value);
            }
        }
        Solution {
            values: self.values,
            edges: self.edges,
            dispatch_seeds: self.dispatch_seeds,
            targets: self.targets,
        }
    }

    fn add_value(&mut self, node: Node, value: Value) {
        if node < self.values.len() && self.values[node].insert(value) {
            self.pending.push_back((node, value));
        }
    }

    fn add_edge(&mut self, from: Node, to: Node) {
        if from == to
            || from >= self.values.len()
            || to >= self.values.len()
            || !self.edge_set.insert((from, to))
        {
            return;
        }
        self.successors[from].push(to);
        self.edges.push((from, to));
        // `to` is not `from`, so the values of `from` stay as they are.
        let values = std::mem::take(&mut self.values[from]);
        for &value in &values {
            self.add_value(to, value);
        }
        self.values[from] = values;
    }

    fn dispatch(&mut self, index: usize, value: Value) {
        let problem = self.problem;
        let dispatch = &problem.dispatches[index];
        let mut callees = vec![value];
        if dispatch.expand {
            callees.extend(
                problem
                    .expansions
                    .get(&value)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
        for callee in callees {
            if !self.handled.insert((index, callee)) {
                continue;
            }
            self.targets[index].insert(callee);
            for (position, operands) in dispatch.arguments.iter().enumerate() {
                let Some(&parameter) = problem.parameters.get(&(callee, position)) else {
                    continue;
                };
                for operand in operands {
                    match *operand {
                        Operand::Value(v) => {
                            self.dispatch_seeds.push((parameter, v));
                            self.add_value(parameter, v);
                        }
                        Operand::Node(n) => self.add_edge(n, parameter),
                    }
                }
            }
            if let (Some(result), Some(&returned)) = (dispatch.result, problem.returns.get(&callee))
            {
                self.add_edge(returned, result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn propagates_along_edges() {
        let problem = Problem {
            node_count: 3,
            seeds: vec![(0, 7)],
            edges: vec![(0, 1), (1, 2)],
            ..Problem::default()
        };
        let solution = solve(&problem);
        assert!(solution.values[2].contains(&7));
    }

    #[test]
    fn edges_added_late_still_carry_earlier_values() {
        // value 1 reaches node 0; a dispatch on node 0 then wires node 2 into 1's parameter.
        let mut problem = Problem {
            node_count: 4,
            seeds: vec![(0, 1), (2, 9)],
            ..Problem::default()
        };
        problem.parameters.insert((1, 0), 3);
        problem.dispatches.push(Dispatch {
            trigger: 0,
            arguments: vec![vec![Operand::Node(2)]],
            result: None,
            expand: false,
        });
        let solution = solve(&problem);
        assert_eq!(solution.targets[0], BTreeSet::from([1]));
        assert!(
            solution.values[3].contains(&9),
            "callback passed through the indirect call"
        );
    }

    #[test]
    fn dispatch_returns_flow_to_result_and_expand() {
        let mut problem = Problem {
            node_count: 4,
            seeds: vec![(0, 1), (1, 5)],
            ..Problem::default()
        };
        problem.returns.insert(2, 1); // value 2 returns node 1
        problem.expansions.insert(1, vec![2]);
        problem.dispatches.push(Dispatch {
            trigger: 0,
            arguments: vec![],
            result: Some(3),
            expand: true,
        });
        let solution = solve(&problem);
        assert_eq!(solution.targets[0], BTreeSet::from([1, 2]));
        assert!(solution.values[3].contains(&5));
    }

    #[test]
    fn cycles_terminate() {
        let problem = Problem {
            node_count: 2,
            seeds: vec![(0, 1)],
            edges: vec![(0, 1), (1, 0)],
            ..Problem::default()
        };
        let solution = solve(&problem);
        assert_eq!(solution.values[0], solution.values[1]);
    }
}
