//! Datum feature graph: memoised, incremental, parallel evaluation (ARCHITECTURE §5).
//!
//! A node's cache key is the hash of its feature ID, its parameters and the content hashes of its
//! inputs. Every evaluation walks the whole graph and reuses cached bodies by key, so:
//! - an edit recomputes only the nodes whose key changed (incremental);
//! - a recomputed node that yields the same body leaves the keys below it unchanged (early cutoff);
//! - going back to old parameters hits the cache (undo for free).
//!
//! Nodes run on rayon as soon as their inputs are done. Results do not depend on thread count.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    ops::RangeInclusive,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use mcadr_brep::{BrepError, TopoId};
use mcadr_math::expr::{ExprError, Num, parameter_values};
use mcadr_ops::{Mode, PatternSource};
pub use mcadr_ops::{Op, Value};

pub type NodeIx = u32;
/// A feature's value, shared between evaluations through the cache.
pub type ValueRef = Arc<Value>;

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    /// Derived from the name, so it survives edits and reordering.
    pub id: TopoId,
    pub op: Op,
    pub inputs: Vec<NodeIx>,
    /// Off (0, or a formula coming to 0): the feature passes its first input on unchanged, as if it
    /// were not there (D159). A variant turns a parent's feature off instead of removing it.
    pub enabled: Num,
    /// What the engineer sees instead of the name, in any language; none: the name is shown. IDs
    /// never derive from it, so it may change freely.
    pub title: Option<String>,
    /// Properties of this feature, separate from its geometry and evaluator key.
    pub metadata: BTreeMap<String, serde_json::Value>,
}

/// The model as a DAG. Inputs always precede the node, so the graph is acyclic by construction.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    nodes: Vec<Node>,
    by_name: BTreeMap<String, NodeIx>,
    /// Model parameters by name: numbers or expressions of each other (D57).
    parameters: BTreeMap<String, Num>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    DuplicateName(String),
    /// Not a valid parameter name, or one some feature still uses.
    Parameter(String),
    UnknownInput {
        node: String,
        input: NodeIx,
    },
    Arity {
        node: String,
        expected: RangeInclusive<usize>,
        got: usize,
    },
    /// A feature taking a turned copy of a part (D247) though only sketches and planes may.
    TurnedCopy {
        node: String,
        copy: String,
    },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateName(n) => write!(f, "a feature named `{n}` already exists"),
            Self::Parameter(m) => write!(f, "{m}"),
            Self::UnknownInput { node, input } => write!(f, "`{node}`: input #{input} is not an earlier feature"),
            Self::TurnedCopy { node, copy } => {
                write!(f, "`{node}`: `{copy}` is a turned copy of a part: only sketches and work planes take from it")
            }
            Self::Arity { node, expected, got } => write!(f, "`{node}` takes {} input(s), got {got}", mcadr_ops::describe_arity(expected.clone())),
        }
    }
}

impl std::error::Error for GraphError {}

impl Graph {
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn find(&self, name: &str) -> Option<NodeIx> {
        self.by_name.get(name).copied()
    }

    fn advanced_group_sources(&self, node: &Node) -> Option<Vec<NodeIx>> {
        let (stride, support) = match &node.op {
            Op::MirrorCuts { external_plane, .. } => (3, *external_plane),
            Op::PatternCuts { circular, .. } => (2, circular.is_some()),
            _ => return None,
        };
        let mut inputs = &node.inputs[1..node.inputs.len() - usize::from(support)];
        let mut advanced = false;
        let mut sources = std::collections::BTreeSet::new();
        while let Some((&index, rest)) = inputs.split_first() {
            let source = &self.nodes[index as usize];
            if let Op::FeatureGroup { edges } = &source.op {
                if !edges.is_empty() {
                    return None;
                }
                for &member in &source.inputs {
                    let op = &self.nodes[member as usize].op;
                    advanced |= matches!(op, Op::EdgeFinish { .. })
                        || matches!(op, Op::Component { part, .. } if part.forming.is_some())
                        || stride == 3 && matches!(op, Op::Extrude { mode: Mode::Join, .. });
                    sources.insert(member);
                }
                inputs = rest;
            } else {
                advanced |= matches!(&source.op, Op::Component { part, .. } if part.forming.is_some());
                sources.insert(index);
                inputs = inputs.get(stride..)?;
            }
        }
        advanced.then(|| sources.into_iter().collect())
    }

    /// Expand live feature groups to the input pairs, triples, or flange chain of a sheet transform.
    pub fn sheet_transform_inputs(&self, node: &Node) -> Result<Vec<NodeIx>, BrepError> {
        if let Op::MirrorFlange { external_plane, .. } = node.op {
            let end = node.inputs.len() - usize::from(external_plane);
            let raw = &node.inputs[1..end];
            if !raw.iter().any(|&ix| matches!(self.nodes[ix as usize].op, Op::FeatureGroup { .. })) {
                return Ok(node.inputs.clone());
            }
            let mut chosen = std::collections::BTreeSet::new();
            for &index in raw {
                let source = &self.nodes[index as usize];
                if let Op::FeatureGroup { edges } = &source.op {
                    if !edges.is_empty() {
                        return Err(BrepError::Unsupported(format!("group `{}` contains edges", source.name)));
                    }
                    chosen.extend(source.inputs.iter().copied());
                } else {
                    chosen.insert(index);
                }
            }
            if chosen.is_empty() {
                return Err(BrepError::Invalid("a flange mirror needs its source flange".into()));
            }
            let history: Vec<_> = std::iter::successors(Some(node.inputs[0]), |&ix| {
                let feature = &self.nodes[ix as usize];
                if matches!(feature.op, Op::Mirror { .. }) { None } else { feature.inputs.first().copied() }
            })
            .collect();
            for &ix in &chosen {
                if !history.contains(&ix) {
                    return Err(BrepError::LostReference(format!("`{}` is outside the input body's history", self.nodes[ix as usize].name)));
                }
            }
            let mut flanges =
                history.iter().enumerate().filter(|(_, ix)| chosen.contains(ix) && matches!(self.nodes[**ix as usize].op, Op::Flange { .. }));
            let Some((at, &flange_ix)) = flanges.next() else {
                return Err(BrepError::LostReference("a flange mirror requires a flange in its source group".into()));
            };
            if flanges.next().is_some() {
                return Err(BrepError::Unsupported("a flange mirror takes one flange".into()));
            }
            let before = self.nodes[flange_ix as usize]
                .inputs
                .first()
                .copied()
                .ok_or_else(|| BrepError::Invalid(format!("`{}` has no input body", self.nodes[flange_ix as usize].name)))?;
            let newer = &history[..at];
            let after = newer.iter().position(|ix| chosen.contains(ix)).map_or(&[][..], |i| &newer[i..]);
            if after.len() + 1 != chosen.len() || after.iter().any(|ix| !chosen.contains(ix)) {
                return Err(BrepError::Unsupported("select the flange and consecutive operations after it in the same body history".into()));
            }
            let mut inputs = Vec::with_capacity(3 + after.len() + usize::from(external_plane));
            inputs.extend([node.inputs[0], before, flange_ix]);
            inputs.extend(after.iter().rev().copied());
            inputs.extend_from_slice(&node.inputs[end..]);
            return Ok(inputs);
        }
        let (stride, support) = match node.op {
            Op::PatternCuts { ref circular, .. } => (2, circular.is_some()),
            Op::MirrorCuts { external_plane, .. } => (3, external_plane),
            _ => return Ok(node.inputs.clone()),
        };
        let end = node.inputs.len() - usize::from(support);
        let mut remaining = &node.inputs[1..end];
        let mut history = None;
        let mut sources = Vec::new();
        while let Some((&index, tail)) = remaining.split_first() {
            let source = &self.nodes[index as usize];
            if let Op::FeatureGroup { edges } = &source.op {
                if !edges.is_empty() {
                    return Err(BrepError::Unsupported(format!("group `{}` contains edges", source.name)));
                }
                let history = history.get_or_insert_with(|| {
                    std::iter::successors(Some(node.inputs[0]), |&ix| {
                        let feature = &self.nodes[ix as usize];
                        if matches!(feature.op, Op::Mirror { .. }) { None } else { feature.inputs.first().copied() }
                    })
                    .collect::<std::collections::BTreeSet<_>>()
                });
                for &member in &source.inputs {
                    let feature = &self.nodes[member as usize];
                    if !history.contains(&member) {
                        return Err(BrepError::LostReference(format!(
                            "group `{}`: `{}` is outside the input body's history",
                            source.name, feature.name
                        )));
                    }
                    let (mode, before, sketch) = match (&feature.op, feature.inputs.as_slice()) {
                        (Op::Extrude { mode, through: true, wall: true, blank_only: false, .. }, &[before, sketch]) => (*mode, before, sketch),
                        _ => {
                            return Err(BrepError::Unsupported(format!(
                                "group `{}`: `{}` is not a repeatable sheet profile",
                                source.name, feature.name
                            )));
                        }
                    };
                    match (stride, mode) {
                        (2, Mode::Join | Mode::Cut) => sources.push([member, sketch, 0]),
                        (3, Mode::Cut) => sources.push([member, before, sketch]),
                        _ => {
                            return Err(BrepError::Unsupported(format!(
                                "group `{}`: `{}` is not supported by {}",
                                source.name,
                                feature.name,
                                node.op.kind()
                            )));
                        }
                    }
                }
                remaining = tail;
            } else {
                let (source, rest) =
                    remaining.split_at_checked(stride).ok_or_else(|| BrepError::Invalid(format!("incomplete {} source", node.op.kind())))?;
                sources.push([source[0], source[1], source.get(2).copied().unwrap_or(0)]);
                remaining = rest;
            }
        }
        if history.is_none() {
            return Ok(node.inputs.clone());
        }
        sources.sort_unstable();
        sources.dedup();
        let mut inputs = vec![node.inputs[0]];
        inputs.extend(sources.into_iter().flat_map(|source| source.into_iter().take(stride)));
        inputs.extend_from_slice(&node.inputs[end..]);
        Ok(inputs)
    }

    pub fn add(&mut self, name: &str, op: Op, inputs: &[NodeIx]) -> Result<NodeIx, GraphError> {
        if self.by_name.contains_key(name) {
            return Err(GraphError::DuplicateName(name.into()));
        }
        if let Some(&input) = inputs.iter().find(|&&i| i as usize >= self.nodes.len()) {
            return Err(GraphError::UnknownInput { node: name.into(), input });
        }
        check_arity(name, &op, inputs.len())?;
        self.check_copies(name, &op, inputs)?;
        let ix = self.nodes.len() as NodeIx;
        self.nodes.push(Node {
            name: name.into(),
            id: TopoId::derive("feature").tag(name).finish(),
            op,
            inputs: inputs.to_vec(),
            enabled: Num::Value(1.0),
            title: None,
            metadata: BTreeMap::new(),
        });
        self.by_name.insert(name.into(), ix);
        Ok(ix)
    }

    pub fn parameters(&self) -> &BTreeMap<String, Num> {
        &self.parameters
    }

    /// Sets parameter `name` to a number or an expression of other parameters.
    pub fn set_parameter(&mut self, name: &str, value: Num) -> Result<(), GraphError> {
        if !mcadr_math::expr::valid_name(name) {
            return Err(GraphError::Parameter(format!("`{name}` is not a valid parameter name: a letter or `_`, then letters, digits or `_`")));
        }
        self.parameters.insert(name.into(), value);
        Ok(())
    }

    pub fn remove_parameter(&mut self, name: &str) -> Result<(), GraphError> {
        self.parameters.remove(name).map(|_| ()).ok_or_else(|| GraphError::Parameter(format!("no parameter named `{name}`")))
    }

    /// Turns a node on or off: a number (0: off) or a formula of the parameters.
    pub fn set_enabled(&mut self, ix: NodeIx, enabled: Num) {
        self.nodes[ix as usize].enabled = enabled;
    }

    pub fn set_title(&mut self, ix: NodeIx, title: Option<String>) {
        self.nodes[ix as usize].title = title;
    }

    pub fn set_metadata(&mut self, ix: NodeIx, metadata: BTreeMap<String, serde_json::Value>) {
        self.nodes[ix as usize].metadata = metadata;
    }

    /// The features nothing else uses: what the model ends in (see [`Evaluation::final_values`]).
    pub fn finals(&self) -> Vec<NodeIx> {
        let users = self.users();
        (0..self.nodes.len() as NodeIx)
            .filter(|&i| users[i as usize].is_empty() && !matches!(self.nodes[i as usize].op, Op::FeatureGroup { .. } | Op::DrawingSheet { .. }))
            .collect()
    }

    /// The features that use each node up, in node order (see [`Evaluation::final_values`]: an
    /// unfold, a sketch, a work plane, a mirror or a body a flange reads a face of uses nothing up).
    pub fn users(&self) -> Vec<Vec<NodeIx>> {
        let mut users = vec![Vec::new(); self.nodes.len()];
        for (k, n) in self.nodes.iter().enumerate().filter(|(_, n)| {
            !matches!(
                n.op,
                Op::FeatureGroup { .. }
                    | Op::DrawingSheet { .. }
                    | Op::Unfold { .. }
                    | Op::Sketch { .. }
                    | Op::Plane { .. }
                    | Op::Axis { .. }
                    | Op::Mirror { .. }
            )
        }) {
            // The flange reads the face, it does not take the body apart (D305): that body, named in
            // `to_face`, stays what the model shows, as the body a work plane is on does. The first
            // input is always the sheet, and a flange to a face of its own sheet still uses it up.
            let read = match &n.op {
                Op::Flange { to_face: Some(t), .. } => n.inputs.iter().skip(1).position(|&i| self.nodes[i as usize].name == t.from).map(|j| j + 1),
                _ => None,
            };
            // Cut transforms consume the current sheet and read their other inputs.
            let inputs =
                if matches!(n.op, Op::MirrorCuts { .. } | Op::MirrorFlange { .. } | Op::PatternCuts { .. }) { &n.inputs[..1] } else { &n.inputs };
            for (j, &i) in inputs.iter().enumerate() {
                if Some(j) != read {
                    users[i as usize].push(k as NodeIx);
                }
            }
        }
        users
    }

    /// A turned copy among `inputs` of an operation that may not take one: an error.
    fn check_copies(&self, name: &str, op: &Op, inputs: &[NodeIx]) -> Result<(), GraphError> {
        match inputs.iter().find(|&&i| !op.takes_turned_copy() && self.nodes[i as usize].op.is_turned_copy()) {
            Some(&i) => Err(GraphError::TurnedCopy { node: name.into(), copy: self.nodes[i as usize].name.clone() }),
            None => Ok(()),
        }
    }

    /// Replaces a node's inputs: earlier nodes, as many as its operation takes (a sketch's
    /// projections taking geometry from other features, D214).
    pub fn set_inputs(&mut self, ix: NodeIx, inputs: &[NodeIx]) -> Result<(), GraphError> {
        self.check_inputs(ix, &self.nodes[ix as usize].op, inputs)?;
        self.nodes[ix as usize].inputs = inputs.to_vec();
        Ok(())
    }

    /// Replaces a node's operation (a parameter edit) keeping its inputs.
    pub fn set_op(&mut self, ix: NodeIx, op: Op) -> Result<(), GraphError> {
        self.check_operation(ix, &op, &self.nodes[ix as usize].inputs)?;
        self.nodes[ix as usize].op = op;
        Ok(())
    }

    /// Replaces the operation and dependencies together, preserving the node's identity.
    pub fn set_operation(&mut self, ix: NodeIx, op: Op, inputs: &[NodeIx]) -> Result<(), GraphError> {
        self.check_operation(ix, &op, inputs)?;
        let node = &mut self.nodes[ix as usize];
        node.op = op;
        node.inputs = inputs.to_vec();
        Ok(())
    }

    fn check_inputs(&self, ix: NodeIx, op: &Op, inputs: &[NodeIx]) -> Result<(), GraphError> {
        let name = &self.nodes[ix as usize].name;
        if let Some(&input) = inputs.iter().find(|&&i| i >= ix) {
            return Err(GraphError::UnknownInput { node: name.clone(), input });
        }
        check_arity(name, op, inputs.len())?;
        self.check_copies(name, op, inputs)
    }

    fn check_operation(&self, ix: NodeIx, op: &Op, inputs: &[NodeIx]) -> Result<(), GraphError> {
        self.check_inputs(ix, op, inputs)?;
        if op.is_turned_copy()
            && let Some(user) = self.nodes.iter().find(|n| n.inputs.contains(&ix) && !n.op.takes_turned_copy())
        {
            return Err(GraphError::TurnedCopy { node: user.name.clone(), copy: self.nodes[ix as usize].name.clone() });
        }
        Ok(())
    }
}

fn check_arity(name: &str, op: &Op, got: usize) -> Result<(), GraphError> {
    if op.arity().contains(&got) { Ok(()) } else { Err(GraphError::Arity { node: name.into(), expected: op.arity(), got }) }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EvalError {
    Op(BrepError),
    /// A number of the operation could not be evaluated.
    Parameter(String),
    /// The named input failed, so this node could not run.
    Input(String),
    /// Turned off, with no input to pass on.
    Disabled,
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Op(e) => e.fmt(f),
            Self::Parameter(m) => write!(f, "parameter: {m}"),
            Self::Input(n) => write!(f, "input `{n}` failed"),
            Self::Disabled => write!(f, "turned off, and it has no input to pass on"),
        }
    }
}

impl std::error::Error for EvalError {}

/// The outcome of one evaluation: a result per node, in node order.
#[derive(Debug)]
pub struct Evaluation {
    pub results: Vec<Result<ValueRef, EvalError>>,
    /// Nodes computed in this evaluation.
    pub computed: usize,
    /// Nodes taken from the cache.
    pub reused: usize,
}

impl Evaluation {
    /// Build selectable folded contours on demand for an edited sheet grid.
    pub fn sheet_pattern_contours(&self, graph: &Graph, name: &str) -> Option<Vec<mcadr_ops::PatternContour>> {
        let index = graph.find(name)?;
        let node = &graph.nodes[index as usize];
        if !matches!(node.op, Op::PatternCuts { circular: None, .. }) || self.results[index as usize].is_err() {
            return None;
        }
        let values = parameter_values(&graph.parameters);
        let lookup = |name: &str| values.get(name).cloned().unwrap_or_else(|| Err(ExprError::Unknown(name.into())));
        if node.enabled.resolve(&lookup).ok()? == 0.0 {
            return None;
        }
        let mut op = node.op.resolve(&lookup).ok()?;
        let result = |ix: NodeIx| self.results[ix as usize].as_ref().ok().cloned();
        let indices = if let Some(members) = graph.advanced_group_sources(node) {
            let mut indices = vec![node.inputs[0]];
            for index in members {
                let member = &graph.nodes[index as usize];
                match (&member.op, member.inputs.as_slice()) {
                    (Op::Extrude { .. }, [_, sketch]) => indices.extend([index, *sketch]),
                    (Op::EdgeFinish { .. }, _) => {}
                    _ => return None,
                }
            }
            indices
        } else {
            graph.sheet_transform_inputs(node).ok()?
        };
        let mut inputs = indices.iter().map(|&ix| result(ix)).collect::<Option<Vec<_>>>()?;
        prepare_sheet_pattern(graph, &indices, &mut op, &mut inputs, &lookup, result).ok()?;
        let refs: Vec<_> = inputs.iter().map(|value| value.as_ref()).collect();
        op.sheet_pattern_contours(node.id, &refs).ok()
    }

    /// Values of the features nothing else uses: what the model ends in. Failed ones are left out.
    /// An unfold uses nothing up: its blank is made for export, the sheet stays what the model
    /// ends in. Nor does a sketch or a work plane on a body's face (D150): they only refer to it,
    /// the body stays.
    pub fn final_values(&self, graph: &Graph) -> Vec<&Value> {
        self.finals(graph).into_iter().map(|i| self.results[i as usize].as_ref().map(|v| v.as_ref())).filter_map(Result::ok).collect()
    }

    /// The features [`Self::final_values`] are of, failed ones too.
    pub fn finals(&self, graph: &Graph) -> Vec<NodeIx> {
        graph.finals()
    }

    /// What the model shows: each of [`Self::finals`] with the feature it stands for. A failed
    /// one stands for the last good state before it, as Inventor shows: the bodies it takes
    /// (through failed features it takes, too) that only failed features use. Sorted.
    pub fn last_good(&self, graph: &Graph) -> Vec<(NodeIx, NodeIx)> {
        let users = graph.users();
        let failed = |i: NodeIx| self.results[i as usize].is_err();
        let mut out = Vec::new();
        for f in graph.finals() {
            if !failed(f) {
                out.push((f, f));
                continue;
            }
            let mut todo = vec![f];
            let mut seen = std::collections::BTreeSet::new();
            while let Some(i) = todo.pop() {
                let node = &graph.nodes[i as usize];
                let inputs = if matches!(node.op, Op::MirrorCuts { .. } | Op::MirrorFlange { .. } | Op::PatternCuts { .. }) {
                    &node.inputs[..1]
                } else {
                    &node.inputs
                };
                for &j in inputs.iter().filter(|&&j| seen.insert(j)) {
                    match &self.results[j as usize] {
                        Err(_) => todo.push(j),
                        Ok(v) if v.body().is_some() && users[j as usize].iter().all(|&u| failed(u)) => out.push((j, f)),
                        Ok(_) => {}
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup_by_key(|p| p.0);
        out
    }
}

/// Evaluates graphs, keeping computed bodies by key across evaluations. The cache is unbounded
/// for now; eviction comes when memory is measured (ARCHITECTURE §5.1).
#[derive(Default)]
pub struct Evaluator {
    cache: Mutex<HashMap<[u8; 32], ValueRef>>,
}

impl Evaluator {
    /// Evaluates every node in the current rayon pool.
    pub fn evaluate(&self, graph: &Graph) -> Evaluation {
        let run = self.run(graph, |_| true);
        let Run { results, computed, reused, .. } = run;
        // Every node runs exactly once: its pending count reaches zero when its last input is done.
        let results = results.into_iter().map(|r| r.into_inner().unwrap_or_else(|| Err(EvalError::Input("<unreached>".into())))).collect();
        Evaluation { results, computed: computed.into_inner(), reused: reused.into_inner() }
    }

    /// Evaluates only `roots` and the nodes they depend on, in the current rayon pool.
    /// Independent sketches therefore do not compute unrelated bodies.
    pub fn evaluate_roots(&self, graph: &Graph, roots: &[NodeIx]) -> Vec<Result<ValueRef, EvalError>> {
        let n = graph.nodes.len();
        let mut active = vec![false; n];
        for &root in roots {
            if let Some(slot) = active.get_mut(root as usize) {
                *slot = true;
            }
        }
        // Inputs always precede the node, so one reverse pass collects every ancestor.
        for i in (0..n).rev() {
            if active[i] {
                for &j in &graph.nodes[i].inputs {
                    active[j as usize] = true;
                }
            }
        }
        let run = self.run(graph, |i| active[i]);
        roots
            .iter()
            .map(|&root| {
                run.results
                    .get(root as usize)
                    .and_then(OnceLock::get)
                    .cloned()
                    .unwrap_or_else(|| Err(EvalError::Input(format!("unknown node #{root}"))))
            })
            .collect()
    }

    fn run<'a>(&'a self, graph: &'a Graph, active: impl Fn(usize) -> bool + Sync) -> Run<'a> {
        let n = graph.nodes.len();
        let mut dependents = vec![Vec::new(); n];
        for (i, node) in graph.nodes.iter().enumerate() {
            if !active(i) {
                continue;
            }
            for &j in &node.inputs {
                dependents[j as usize].push(i as NodeIx);
            }
        }
        let values = parameter_values(&graph.parameters);
        let run = Run {
            graph,
            values,
            evaluator: self,
            results: (0..n).map(|_| OnceLock::new()).collect(),
            pending: graph.nodes.iter().map(|node| AtomicUsize::new(node.inputs.len())).collect(),
            dependents,
            computed: AtomicUsize::new(0),
            reused: AtomicUsize::new(0),
        };
        rayon::scope(|s| {
            for (i, node) in graph.nodes.iter().enumerate() {
                if node.inputs.is_empty() && active(i) {
                    let run = &run;
                    s.spawn(move |s| run.step(s, i));
                }
            }
        });
        run
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 32], ValueRef>> {
        // A panic while holding the lock cannot leave the map half-updated: insert is atomic.
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn prepare_sheet_pattern(
    graph: &Graph,
    indices: &[NodeIx],
    op: &mut std::borrow::Cow<'_, Op>,
    inputs: &mut Vec<ValueRef>,
    lookup: &impl Fn(&str) -> Result<f64, ExprError>,
    result: impl Fn(NodeIx) -> Option<ValueRef>,
) -> Result<(), EvalError> {
    if matches!(op.as_ref(), Op::PatternCuts { .. })
        && let Op::PatternCuts { profiles, circular, .. } = op.to_mut()
    {
        let end = indices.len() - usize::from(circular.is_some());
        let (sources, rest) = indices[1..end].as_chunks::<2>();
        if !rest.is_empty() {
            return Err(EvalError::Op(BrepError::Invalid("a cut grid needs pairs of source cuts and sketches".into())));
        }
        profiles.reserve(sources.len());
        for &[cut, sketch] in sources {
            let source = &graph.nodes[cut as usize];
            let enabled = source.enabled.resolve(lookup).map_err(|e| EvalError::Parameter(format!("enabled: {e}")))?;
            let lost = || EvalError::Op(BrepError::LostReference(format!("`{}` is disabled or has changed its pattern source", source.name)));
            if enabled == 0.0 {
                return Err(lost());
            }
            let kind = match (&source.op, source.inputs.as_slice()) {
                (Op::Extrude { mode: mode @ (Mode::Cut | Mode::Join), through: true, wall: true, blank_only: false, profiles, .. }, [_, s])
                    if *s == sketch =>
                {
                    PatternSource::Extrude { profiles: profiles.clone(), grow: *mode == Mode::Join }
                }
                (Op::MirrorCuts { external_plane, .. }, [before, ..]) => {
                    let mirror_inputs = graph.sheet_transform_inputs(source).map_err(EvalError::Op)?;
                    let end = mirror_inputs.len() - usize::from(*external_plane);
                    if !mirror_inputs[1..end].as_chunks::<3>().0.iter().any(|pair| pair[2] == sketch) {
                        return Err(lost());
                    }
                    let before_body = result(*before).ok_or_else(lost)?;
                    let index = inputs.len();
                    inputs.push(before_body);
                    PatternSource::Mirror { before: index }
                }
                _ => return Err(lost()),
            };
            profiles.push((source.id, kind));
        }
    }
    Ok(())
}

struct Run<'a> {
    graph: &'a Graph,
    /// Parameter values, computed once per evaluation.
    values: BTreeMap<String, Result<f64, ExprError>>,
    evaluator: &'a Evaluator,
    results: Vec<OnceLock<Result<ValueRef, EvalError>>>,
    pending: Vec<AtomicUsize>,
    dependents: Vec<Vec<NodeIx>>,
    computed: AtomicUsize,
    reused: AtomicUsize,
}

impl<'a> Run<'a> {
    /// Runs node `i`, then the nodes it made ready: all but one are spawned, the last one runs on
    /// this thread, so a chain stays on one core instead of hopping between threads.
    fn step<'s>(&'s self, s: &rayon::Scope<'s>, mut i: usize) {
        loop {
            let _ = self.results[i].set(self.eval_node(i));
            let mut next = None;
            for &d in &self.dependents[i] {
                if self.pending[d as usize].fetch_sub(1, Ordering::AcqRel) == 1
                    && let Some(prev) = next.replace(d as usize)
                {
                    s.spawn(move |s| self.step(s, prev));
                }
            }
            match next {
                Some(d) => i = d,
                None => return,
            }
        }
    }

    fn eval_sheet_group(&self, node: &Node, members: &[NodeIx]) -> Result<ValueRef, EvalError> {
        let lookup = |n: &str| self.values.get(n).cloned().unwrap_or_else(|| Err(ExprError::Unknown(n.into())));
        let result = |i: NodeIx| {
            self.results[i as usize]
                .get()
                .and_then(|value| value.as_ref().ok())
                .map(|value| value.as_ref())
                .ok_or_else(|| EvalError::Input(self.graph.nodes[i as usize].name.clone()))
        };
        let op = node.op.resolve(&lookup).map_err(EvalError::Parameter)?;
        let target_ix = node.inputs[0];
        let target = result(target_ix)?;
        let has_support = match node.op {
            Op::MirrorCuts { external_plane, .. } => external_plane,
            Op::PatternCuts { ref circular, .. } => circular.is_some(),
            _ => false,
        };
        let support = has_support.then(|| result(node.inputs[node.inputs.len() - 1])).transpose()?;
        let mut history = std::collections::BTreeSet::new();
        let mut current = Some(target_ix);
        while let Some(ix) = current {
            history.insert(ix);
            let source = &self.graph.nodes[ix as usize];
            current = if matches!(source.op, Op::Mirror { .. }) { None } else { source.inputs.first().copied() };
        }
        let mut definitions = Vec::with_capacity(members.len());
        for &ix in members {
            let member = &self.graph.nodes[ix as usize];
            if !history.contains(&ix) || member.enabled.resolve(&lookup).map_err(|e| EvalError::Parameter(format!("enabled: {e}")))? == 0.0 {
                return Err(EvalError::Op(BrepError::LostReference(format!(
                    "sheet group: `{}` is disabled or outside the input history",
                    member.name
                ))));
            }
            result(ix)?;
            let (before, sketch) = match (&member.op, member.inputs.as_slice()) {
                (Op::Extrude { .. }, &[before, sketch]) => (result(before)?, Some(result(sketch)?)),
                (Op::Component { part, .. }, &[before, sketch]) if part.forming.is_some() => (result(before)?, Some(result(sketch)?)),
                (Op::EdgeFinish { .. }, &[before]) => (result(before)?, None),
                _ => {
                    return Err(EvalError::Op(BrepError::Unsupported(format!(
                        "sheet group cannot repeat `{}` with an edge finish or mirrored addition",
                        member.name
                    ))));
                }
            };
            let op = member.op.resolve(&lookup).map_err(EvalError::Parameter)?;
            definitions.push((member.id, op, before, sketch));
        }
        let mut hash = blake3::Hasher::new();
        hash.update(b"sheet_group");
        hash.update(&node.id.0.to_le_bytes());
        hash.update(&target.hash());
        op.hash_params(&mut hash);
        if let Some(value) = support {
            hash.update(&value.hash());
        }
        let effects: Vec<_> = definitions
            .iter()
            .map(|(id, op, before, sketch)| {
                hash.update(&id.0.to_le_bytes());
                op.hash_params(&mut hash);
                hash.update(&before.hash());
                if let Some(sketch) = sketch {
                    hash.update(&sketch.hash());
                }
                mcadr_ops::SheetGroupSource { id: *id, op: op.as_ref(), before, sketch: *sketch }
            })
            .collect();
        self.cached_value(*hash.finalize().as_bytes(), || mcadr_ops::repeat_sheet_group(node.id, &op, target, support, &effects))
    }

    fn cached_value(&self, key: [u8; 32], compute: impl FnOnce() -> Result<Value, BrepError>) -> Result<ValueRef, EvalError> {
        if let Some(value) = self.evaluator.cache().get(&key).cloned() {
            self.reused.fetch_add(1, Ordering::Relaxed);
            return Ok(value);
        }
        let value = Arc::new(compute().map_err(EvalError::Op)?);
        self.computed.fetch_add(1, Ordering::Relaxed);
        self.evaluator.cache().insert(key, value.clone());
        Ok(value)
    }

    fn eval_node(&self, i: usize) -> Result<ValueRef, EvalError> {
        let node = &self.graph.nodes[i];
        if let Some(members) = self.graph.advanced_group_sources(node) {
            let lookup = |n: &str| self.values.get(n).cloned().unwrap_or_else(|| Err(ExprError::Unknown(n.into())));
            if node.enabled.resolve(&lookup).map_err(|e| EvalError::Parameter(format!("enabled: {e}")))? == 0.0 {
                return self.results[node.inputs[0] as usize].get().and_then(|v| v.as_ref().ok()).cloned().ok_or(EvalError::Disabled);
            }
            return self.eval_sheet_group(node, &members);
        }
        let expanded = matches!(node.op, Op::PatternCuts { .. } | Op::MirrorCuts { .. } | Op::MirrorFlange { .. })
            .then(|| self.graph.sheet_transform_inputs(node))
            .transpose()
            .map_err(EvalError::Op)?;
        let indices = expanded.as_deref().unwrap_or(&node.inputs);
        let mut inputs = Vec::with_capacity(indices.len());
        for &j in indices {
            match self.results[j as usize].get() {
                Some(Ok(b)) => inputs.push(b.clone()),
                _ => return Err(EvalError::Input(self.graph.nodes[j as usize].name.clone())),
            }
        }
        // Numbers are evaluated before the key: a parameter edit recomputes exactly the features
        // whose numbers change.
        let lookup = |n: &str| self.values.get(n).cloned().unwrap_or_else(|| Err(ExprError::Unknown(n.into())));
        // Off: the first input as it came, its own key and all (D159).
        if node.enabled.resolve(&lookup).map_err(|e| EvalError::Parameter(format!("enabled: {e}")))? == 0.0 {
            return inputs.into_iter().next().ok_or(EvalError::Disabled);
        }
        if matches!(node.op, Op::Flange { path: true, .. }) {
            let group = &self.graph.nodes[indices[1] as usize];
            if group.inputs.as_slice() != &indices[..1] || !matches!(&group.op, Op::FeatureGroup { edges } if !edges.is_empty()) {
                return Err(EvalError::Op(BrepError::LostReference(format!("`{}` is not an edge group of the flange's input body", group.name))));
            }
        }
        let mut op = node.op.resolve(&lookup).map_err(EvalError::Parameter)?;
        prepare_sheet_pattern(self.graph, indices, &mut op, &mut inputs, &lookup, |ix| self.results[ix as usize].get()?.as_ref().ok().cloned())?;
        if matches!(op.as_ref(), Op::MirrorFlange { .. })
            && let Op::MirrorFlange { flange, external_plane, .. } = op.to_mut()
        {
            let source = &self.graph.nodes[indices[2] as usize];
            let enabled = source.enabled.resolve(&lookup).map_err(|err| EvalError::Parameter(format!("enabled: {err}")))?;
            let is_path_flange = matches!(&source.op, Op::Flange { path: true, .. });
            if enabled == 0.0
                || !matches!(&source.op, Op::Flange { .. })
                || source.inputs.first() != Some(&indices[1])
                || (!is_path_flange && source.inputs.len() != 1)
            {
                return Err(EvalError::Op(BrepError::LostReference(format!("`{}` is no longer an applicable flange", source.name))));
            }
            let end = indices.len() - usize::from(*external_plane);
            let effects = indices
                .get(3..end)
                .ok_or_else(|| EvalError::Op(BrepError::Invalid("a flange mirror needs its source flange and before body".into())))?;
            let is_cut = |op: &Op| matches!(op, Op::Extrude { mode: Mode::Cut, through: true, wall: true, blank_only: false, .. });
            let mut previous = indices[2];
            for &ix in effects {
                let effect = &self.graph.nodes[ix as usize];
                let on = effect.enabled.resolve(&lookup).map_err(|err| EvalError::Parameter(format!("enabled: {err}")))?;
                let cut_pattern = if let Op::PatternCuts { circular, .. } = &effect.op {
                    let inputs = self.graph.sheet_transform_inputs(effect).map_err(EvalError::Op)?;
                    let end = inputs.len() - usize::from(circular.is_some());
                    let (sources, remainder) = inputs[1..end].as_chunks::<2>();
                    remainder.is_empty()
                        && sources.iter().all(|&[cut, _]| {
                            let op = &self.graph.nodes[cut as usize].op;
                            is_cut(op) || matches!(op, Op::MirrorCuts { .. })
                        })
                } else {
                    false
                };
                if on == 0.0 || !(is_cut(&effect.op) || cut_pattern) || effect.inputs.first() != Some(&previous) {
                    return Err(EvalError::Op(BrepError::LostReference(format!("`{}` no longer makes holes on the mirrored flange", effect.name))));
                }
                previous = ix;
            }
            *flange = Some(Box::new(source.op.resolve(&lookup).map_err(EvalError::Parameter)?.into_owned()));
        }
        let mut h = blake3::Hasher::new();
        h.update(&node.id.0.to_le_bytes());
        op.hash_params(&mut h);
        for b in &inputs {
            h.update(&b.hash());
        }
        let key = *h.finalize().as_bytes();
        self.cached_value(key, || {
            let refs: Vec<&Value> = inputs.iter().map(|b| b.as_ref()).collect();
            let names: Vec<&str> = indices.iter().map(|&j| self.graph.nodes[j as usize].name.as_str()).collect();
            op.eval_named(node.id, &refs, &names)
        })
    }
}
