//! Plans a frame's layers so that they share render passes.
//!
//! As recorded, a layer costs a pass for its content, one or two for each
//! filter, and one more to go on with the target it is composited onto. The
//! plan cuts the frame's stores into versions, from a clear or a filter's
//! result to the last read before the next, and draws the versions that do
//! not depend on each other side by side in one image, a page: all the
//! contents in one pass, then all their first filter draws in the next. What
//! reads them goes on in one pass of its own.
//!
//! Only images whose contents nothing reads after the frame take part. A
//! version read in a way a cell of a page cannot serve keeps its own image,
//! as does everything that has to follow it; the frame then draws those as
//! recorded.

use fnv::{FnvHashMap, FnvHashSet};

use super::{Command, CommandType, Params, RenderTarget, ShaderType, Vertex};
use crate::{BlendFactor, CompositeOperationState, ImageFilter, ImageId};

/// The bytes that the versions drawn together may take, not counting what
/// their pages leave empty. More of them share a pass the larger it is, and
/// all of it is live at once. Twice
/// as much saved a Mali-G52 a few percent and an Apple A14 nothing.
pub(crate) const PAGE_BUDGET: u64 = 16 << 20;

/// Pages are sized in steps of this, so that frames alike reuse them.
const PAGE_STEP: u32 = 128;

/// No cell, no node.
pub(crate) const NONE: u32 = u32::MAX;

/// A rectangle's left, top, right and bottom edge, in texel rows.
type Rect = [u32; 4];

/// What a frame draws, in the order it draws it.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub(crate) steps: Vec<Step>,
    pub(crate) cells: Vec<Cell>,
    pub(crate) pages: Vec<Page>,
    /// The cell each command's image is in, or `NONE`.
    pub(crate) reads: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    /// What follows draws on this target, as it was left.
    Target(RenderTarget),
    /// What follows draws on this page, cleared.
    Page(u32),
    /// The commands that follow draw in this cell of the page.
    Cell(u32),
    /// Draws the command.
    Command(u32),
    /// Draws pass `axis` of the filter command from one cell into another.
    /// A generated image has no source.
    Filter {
        command: u32,
        axis: usize,
        source: u32,
        target: u32,
    },
}

/// Where a version is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cell {
    /// The size of the image it is a version of.
    pub(crate) size: [u32; 2],
    /// The part of that image the cell holds; the rest is transparent.
    pub(crate) rect: Rect,
    pub(crate) page: u32,
    /// Where on the page the part's corner is.
    pub(crate) at: [u32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Page {
    pub(crate) size: [u32; 2],
    /// Pages of one group hold cells that are live together. Those of
    /// another may take the same texture.
    pub(crate) group: u32,
}

/// One version of an image.
#[derive(Debug)]
struct Node {
    size: [u32; 2],
    /// What it draws, or nothing.
    content: Option<Rect>,
    /// It is needed beyond its content.
    whole: bool,
    /// It is read between its pixels, and so a pixel beyond its content.
    ring: bool,
    /// It has an image of its own.
    own: bool,
    /// The filter command and pass that starts it.
    filter: Option<(u32, usize, u32)>,
    /// The transparent clear that starts it, which a page's own replaces.
    clear: u32,
    first: u32,
    last_read: u32,
    level: u32,
}

impl Node {
    fn rect(&self) -> Rect {
        if self.whole {
            [0, 0, self.size[0], self.size[1]]
        } else {
            let ring = u32::from(self.ring);
            self.content
                .map_or([0; 4], |content| spread(content, [ring; 2], self.size))
        }
    }

    fn area(&self) -> u64 {
        let [left, top, right, bottom] = self.rect();
        u64::from(right - left) * u64::from(bottom - top)
    }
}

/// Draws on one target in a row.
#[derive(Debug)]
struct Run {
    target: RenderTarget,
    node: u32,
    start: u32,
    end: u32,
}

#[derive(Clone, Copy, Debug)]
enum Item {
    Node(u32),
    Run(u32),
}

struct Planner<'a> {
    commands: &'a [Command],
    verts: &'a [Vertex],
    size_of: &'a dyn Fn(ImageId) -> Option<[u32; 2]>,
    frame_local: FnvHashSet<ImageId>,
    /// The current version of each frame-local image.
    current: FnvHashMap<ImageId, u32>,
    /// Images other than those that the frame draws into.
    written: FnvHashSet<ImageId>,
    nodes: Vec<Node>,
    runs: Vec<Run>,
    items: Vec<Item>,
    /// Which node reads which, and whether as a filter does: from an image
    /// of its own if it draws into one.
    edges: Vec<(u32, u32, bool)>,
    reads: Vec<u32>,
}

/// Plans `commands`, or returns `None` if nothing in them can share a pass.
/// `frame_local` lists the images that hold nothing after the frame.
pub(crate) fn plan(
    commands: &[Command],
    verts: &[Vertex],
    frame_local: &[ImageId],
    size_of: &dyn Fn(ImageId) -> Option<[u32; 2]>,
    max_page_size: u32,
    budget: u64,
) -> Option<Plan> {
    if frame_local.is_empty() {
        return None;
    }
    let mut planner = Planner {
        commands,
        verts,
        size_of,
        frame_local: frame_local.iter().copied().collect(),
        current: FnvHashMap::default(),
        written: FnvHashSet::default(),
        nodes: Vec::new(),
        runs: Vec::new(),
        items: Vec::new(),
        edges: Vec::new(),
        reads: vec![NONE; commands.len()],
    };
    planner.read_commands();
    for node in &mut planner.nodes {
        node.own |= node.size.iter().any(|&side| side > max_page_size);
    }
    planner.keep_dependents();
    planner.keep_oversized_trees(budget / 4);
    if planner.nodes.iter().all(|node| node.own) {
        return None;
    }
    Some(planner.schedule(budget / 4, max_page_size))
}

impl Planner<'_> {
    fn read_commands(&mut self) {
        let mut target = RenderTarget::Screen;
        for (index, command) in self.commands.iter().enumerate() {
            let index = index as u32;
            match &command.cmd_type {
                CommandType::SetRenderTarget(to) => target = *to,
                CommandType::RenderFilteredImage { target_image, filter } => {
                    self.read_filter(index, command, *target_image, filter);
                }
                CommandType::StartBlur { target_image, .. } => {
                    // It reads the target it interrupts.
                    let node = self.version(target, index);
                    self.keep(node);
                    let blurred = self.start_version(*target_image, index);
                    self.keep(blurred);
                    self.draw(target, node, index);
                }
                CommandType::ClearRect { color, keep_clip } => {
                    let image = match target {
                        RenderTarget::Image(image) if self.frame_local.contains(&image) => image,
                        _ => {
                            let node = self.version(target, index);
                            self.draw(target, node, index);
                            continue;
                        }
                    };
                    let size = (self.size_of)(image).unwrap_or_default();
                    if *keep_clip || self.covered(command, size) != Some([0, 0, size[0], size[1]]) {
                        // It writes over what is there, transparent or not.
                        let node = self.version(target, index);
                        self.nodes[node as usize].whole = true;
                        self.draw(target, node, index);
                        continue;
                    }
                    let node = self.start_version(image, index);
                    if color.a == 0.0 {
                        self.nodes[node as usize].clear = index;
                    } else {
                        self.nodes[node as usize].whole = true;
                    }
                    self.draw(target, node, index);
                }
                _ => self.read_draw(index, command, target),
            }
        }
    }

    fn read_filter(&mut self, index: u32, command: &Command, target_image: ImageId, filter: &ImageFilter) {
        let source_image = command.image;
        let generated = matches!(filter, ImageFilter::Turbulence { .. });
        let source = source_image
            .and_then(|image| self.current.get(&image).copied())
            .unwrap_or(NONE);
        let size = (self.size_of)(target_image).unwrap_or_default();
        // A pass that blends reads its backdrop as well.
        let from = self.nodes.get(source as usize).map_or(size, |source| source.size);
        let resamples = from != size && !generated;
        let matrix = matches!(filter, ImageFilter::ColorMatrix { .. } | ImageFilter::Crop { .. });
        let placeable = self.frame_local.contains(&target_image)
            && !matches!(filter, ImageFilter::Blend { .. })
            && (generated || (source != NONE && (matrix || !resamples)));
        if source != NONE {
            self.nodes[source as usize].last_read = index;
            self.nodes[source as usize].ring |= resamples;
            self.reads[index as usize] = source;
        }
        if let Some(backdrop) = command.glyph_texture.image_id() {
            let backdrop = self.current.get(&backdrop).copied().unwrap_or(NONE);
            self.keep(backdrop);
        }
        // What the source holds, turned over: a pass writes the row it
        // reads, counted from the other end.
        let content = if source == NONE {
            None
        } else {
            self.nodes[source as usize].content
        };
        let offset = |image| {
            if let ImageFilter::Offset { dx, dy } = filter {
                spread(
                    turned(image, size),
                    [dx.abs().ceil() as u32 + 1, dy.abs().ceil() as u32 + 1],
                    size,
                )
            } else {
                turned(resampled(image, from, size), size)
            }
        };
        let crop = command.crop.map(|[x, y, w, h]| [x, y, x + w, y + h]);
        let mut previous = source;
        for axis in 0..if filter.two_pass() { 2 } else { 1 } {
            let last = axis == 1 || !filter.two_pass();
            let image = if last {
                target_image
            } else {
                match command.filter_scratch {
                    Some(scratch) => scratch,
                    None => return,
                }
            };
            let content = if previous == NONE {
                None
            } else if previous == source {
                content
            } else {
                self.nodes[previous as usize].content
            };
            let node = self.start_version(image, index);
            let reach = filter_reach(filter, axis);
            let drawn = &mut self.nodes[node as usize];
            drawn.filter = Some((index, axis, previous));
            drawn.content = content.map(|content| match reach {
                Some(reach) => spread(turned(content, size), reach, size),
                None => offset(content),
            });
            let paints_everywhere = generated
                || (last
                    && command
                        .fused
                        .post_matrix
                        .is_some_and(|matrix| !keeps_transparent(&matrix)))
                || matches!(filter, ImageFilter::ColorMatrix { matrix } if !keeps_transparent(matrix));
            if paints_everywhere {
                drawn.content = Some([0, 0, size[0], size[1]]);
                // It has to have an image to read, be that an empty one.
                if previous != NONE {
                    self.nodes[previous as usize].whole = true;
                }
            }
            let drawn = &mut self.nodes[node as usize];
            if let Some(crop) = crop.filter(|_| last) {
                drawn.content = drawn.content.and_then(|content| meet(content, crop));
            }
            drawn.own |= !placeable;
            if previous != NONE {
                self.edges.push((node, previous, true));
                self.nodes[previous as usize].last_read = index;
            }
            previous = node;
        }
        if !placeable {
            self.keep(source);
            self.written.insert(target_image);
        }
    }

    fn read_draw(&mut self, index: u32, command: &Command, target: RenderTarget) {
        let node = self.version(target, index);
        let operation = &command.composite_operation;
        let source = command.image.map_or(NONE, |image| {
            self.current.get(&image).copied().unwrap_or_else(|| {
                if self.written.contains(&image) {
                    self.keep(node);
                }
                NONE
            })
        });
        let masks = [command.glyph_texture.image_id(), clip_mask(command)];
        for image in masks.into_iter().flatten() {
            if let Some(&read) = self.current.get(&image) {
                self.keep(read);
                self.keep(node);
            } else if self.written.contains(&image) {
                self.keep(node);
            }
        }
        let mut drawn = None;
        if source != NONE {
            self.reads[index as usize] = source;
            let read = &mut self.nodes[source as usize];
            read.last_read = index;
            match placed_read(command, read.size) {
                Some(placed) => {
                    read.whole |= !ignores_transparent(operation);
                    // Without its source's content it draws nothing.
                    if !read.whole {
                        drawn = Some(read.content.map(|content| placed.on_target(content)));
                    }
                }
                None => read.own = true,
            }
            if node != NONE {
                self.edges.push((node, source, false));
            }
        }
        // A clip writes the stencil alone.
        let inks = !matches!(command.cmd_type, CommandType::ClipFill | CommandType::ClipReset { .. });
        if node != NONE && inks && adds_ink(operation) {
            let size = self.nodes[node as usize].size;
            let covered = self.covered(command, size).and_then(|covered| match drawn {
                None => Some(covered),
                Some(None) => None,
                Some(Some([left, top, right, bottom])) => {
                    // Rows count from the bottom of a target's image.
                    let height = size[1] as f32;
                    meet(covered, round_out([left, height - bottom, right, height - top], size)?)
                }
            });
            let content = &mut self.nodes[node as usize].content;
            *content = match (*content, covered) {
                (Some(a), Some(b)) => Some([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
                (a, b) => a.or(b),
            };
        }
        self.draw(target, node, index);
    }

    /// The texel rows of an image of `size` that the command's vertices, and
    /// its clip, leave it to draw in.
    fn covered(&self, command: &Command, size: [u32; 2]) -> Option<Rect> {
        let (mut min, mut max) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        let ranges = command
            .drawables
            .iter()
            .flat_map(|drawable| [drawable.fill_verts, drawable.stroke_verts])
            .chain([command.triangles_verts])
            .flatten();
        for (start, count) in ranges {
            for vertex in &self.verts[start..start + count] {
                min = [min[0].min(vertex.x), min[1].min(vertex.y)];
                max = [max[0].max(vertex.x), max[1].max(vertex.y)];
            }
        }
        let height = size[1] as f32;
        let covered = round_out([min[0], height - max[1], max[0], height - min[1]], size)?;
        match command.clip_bounds(size) {
            Some([x, y, w, h]) => meet(covered, [x, size[1] - y - h, x + w, size[1] - y]),
            None => Some(covered),
        }
    }

    /// The version of the target's image that is being drawn, or `NONE` for
    /// a target that has none.
    fn version(&mut self, target: RenderTarget, index: u32) -> u32 {
        let RenderTarget::Image(image) = target else {
            return NONE;
        };
        if !self.frame_local.contains(&image) {
            self.written.insert(image);
            return NONE;
        }
        match self.current.get(&image).copied() {
            Some(node) => {
                // Drawn on after it was read, it is not one version.
                if self.nodes[node as usize].last_read != NONE {
                    self.keep(node);
                }
                node
            }
            None => {
                let node = self.start_version(image, index);
                self.keep(node);
                node
            }
        }
    }

    fn start_version(&mut self, image: ImageId, index: u32) -> u32 {
        let node = self.nodes.len() as u32;
        self.nodes.push(Node {
            size: (self.size_of)(image).unwrap_or_default(),
            content: None,
            whole: false,
            ring: false,
            own: !self.frame_local.contains(&image),
            filter: None,
            clear: NONE,
            first: index,
            last_read: NONE,
            level: 0,
        });
        self.current.insert(image, node);
        self.items.push(Item::Node(node));
        node
    }

    fn keep(&mut self, node: u32) {
        if node != NONE {
            self.nodes[node as usize].own = true;
        }
    }

    fn draw(&mut self, target: RenderTarget, node: u32, index: u32) {
        if let Some(run) = self.runs.last_mut() {
            if run.node == node && run.target == target && run.end == index {
                run.end += 1;
                return;
            }
        }
        self.items.push(Item::Run(self.runs.len() as u32));
        self.runs.push(Run {
            target,
            node,
            start: index,
            end: index + 1,
        });
    }

    /// Keeps every version that depends on a kept one in an image of its own.
    fn keep_dependents(&mut self) {
        loop {
            let mut changed = false;
            let mut visit = |&(reader, read, filter): &(u32, u32, bool), nodes: &mut [Node]| {
                let (a, b) = (nodes[reader as usize].own, nodes[read as usize].own);
                if b && !a {
                    nodes[reader as usize].own = true;
                    changed = true;
                } else if a && !b && filter {
                    nodes[read as usize].own = true;
                    changed = true;
                }
            };
            for edge in &self.edges {
                visit(edge, &mut self.nodes);
            }
            for edge in self.edges.iter().rev() {
                visit(edge, &mut self.nodes);
            }
            if !changed {
                return;
            }
        }
    }

    /// The end of the commands that `item`'s versions are live over, and
    /// where it starts.
    fn span(&self, item: Item) -> (u32, u32) {
        match item {
            Item::Node(node) => {
                let node = &self.nodes[node as usize];
                let end = if node.own || node.last_read == NONE {
                    node.first
                } else {
                    node.last_read
                };
                (node.first, end)
            }
            Item::Run(run) => (self.runs[run as usize].start, self.runs[run as usize].start),
        }
    }

    /// Whether a page draws the version: one that nothing reads is not drawn.
    fn is_placed(&self, node: u32) -> bool {
        let node = &self.nodes[node as usize];
        !node.own && node.last_read != NONE
    }

    /// Splits the items into trees: the versions of each are live together,
    /// and none is live from one to the next.
    fn trees(&self) -> Vec<(std::ops::Range<usize>, u64)> {
        let mut trees: Vec<(std::ops::Range<usize>, u64)> = Vec::new();
        let mut live_until = 0;
        for (at, &item) in self.items.iter().enumerate() {
            let (first, end) = self.span(item);
            if trees.is_empty() || first > live_until {
                trees.push((at..at, 0));
            }
            live_until = live_until.max(end);
            let (range, area) = trees.last_mut().expect("just pushed");
            range.end = at + 1;
            if let Item::Node(node) = item {
                if self.is_placed(node) {
                    *area += self.nodes[node as usize].area();
                }
            }
        }
        trees
    }

    /// Gives the outermost versions of trees larger than `budget` pixels
    /// images of their own, until what they hold fits.
    fn keep_oversized_trees(&mut self, budget: u64) {
        for round in 0.. {
            let mut changed = false;
            for (range, area) in self.trees() {
                if area <= budget {
                    continue;
                }
                let nodes = || {
                    self.items[range.clone()].iter().filter_map(|item| match item {
                        Item::Node(node) if self.is_placed(*node) => Some(*node),
                        _ => None,
                    })
                };
                let last = nodes().map(|node| self.nodes[node as usize].last_read).max();
                let kept: Vec<u32> = nodes()
                    .filter(|&node| round >= 16 || Some(self.nodes[node as usize].last_read) == last)
                    .collect();
                for node in kept {
                    self.nodes[node as usize].own = true;
                    changed = true;
                }
            }
            if !changed {
                return;
            }
            self.keep_dependents();
        }
    }

    fn schedule(mut self, budget: u64, max_page_size: u32) -> Plan {
        let mut runs_of: Vec<Vec<u32>> = vec![Vec::new(); self.nodes.len()];
        for (at, run) in self.runs.iter().enumerate() {
            if run.node != NONE {
                runs_of[run.node as usize].push(at as u32);
            }
        }
        for at in 0..self.edges.len() {
            // The edges are in the order of their readers' draws, and a
            // version is complete before it is read.
            let (reader, read, _) = self.edges[at];
            if !self.nodes[reader as usize].own && !self.nodes[read as usize].own {
                let level = self.nodes[read as usize].level + 1;
                let reader = &mut self.nodes[reader as usize];
                reader.level = reader.level.max(level);
            }
        }

        let mut plan = Plan {
            cells: self
                .nodes
                .iter()
                .map(|node| Cell {
                    size: node.size,
                    rect: node.rect(),
                    page: NONE,
                    at: [0, 0],
                })
                .collect(),
            ..Plan::default()
        };
        plan.steps.reserve(self.commands.len());
        let mut group = Vec::new();
        let (mut area, mut groups) = (0, 0);
        for (range, tree) in self.trees() {
            if area + tree > budget && !group.is_empty() {
                self.schedule_group(&mut plan, &group, &runs_of, groups, max_page_size);
                group.clear();
                groups += 1;
                area = 0;
            }
            area += tree;
            group.extend(range);
        }
        self.schedule_group(&mut plan, &group, &runs_of, groups, max_page_size);
        plan.reads = self.reads;
        for read in &mut plan.reads {
            if *read != NONE && self.nodes[*read as usize].own {
                *read = NONE;
            }
        }
        plan
    }

    /// The group's pages, level by level, and then what draws on targets of
    /// their own, in the order recorded.
    fn schedule_group(&self, plan: &mut Plan, group: &[usize], runs_of: &[Vec<u32>], number: u32, max_page_size: u32) {
        let mut levels: Vec<Vec<u32>> = Vec::new();
        for &at in group {
            if let Item::Node(node) = self.items[at] {
                if self.is_placed(node) && self.nodes[node as usize].area() > 0 {
                    let level = self.nodes[node as usize].level as usize;
                    if levels.len() <= level {
                        levels.resize_with(level + 1, Vec::new);
                    }
                    levels[level].push(node);
                }
            }
        }
        for level in levels {
            for page in pack(&level, &mut plan.cells, max_page_size) {
                let index = plan.pages.len() as u32;
                plan.pages.push(Page {
                    size: page.size,
                    group: number,
                });
                plan.steps.push(Step::Page(index));
                for &node in &page.cells {
                    plan.cells[node as usize].page = index;
                    if let Some((command, axis, source)) = self.nodes[node as usize].filter {
                        plan.steps.push(Step::Filter {
                            command,
                            axis,
                            source,
                            target: node,
                        });
                    }
                }
                for &node in &page.cells {
                    if runs_of[node as usize].is_empty() {
                        continue;
                    }
                    plan.steps.push(Step::Cell(node));
                    for &run in &runs_of[node as usize] {
                        let run = &self.runs[run as usize];
                        let clear = self.nodes[node as usize].clear;
                        plan.steps
                            .extend((run.start..run.end).filter(|&at| at != clear).map(Step::Command));
                    }
                }
            }
        }
        let mut target = None;
        for &at in group {
            match self.items[at] {
                Item::Node(node) => {
                    let node = &self.nodes[node as usize];
                    // A filter's last pass stands for all of it.
                    if let Some((command, axis, _)) = node.filter.filter(|_| node.own) {
                        let two_pass = matches!(
                            &self.commands[command as usize].cmd_type,
                            CommandType::RenderFilteredImage { filter, .. } if filter.two_pass()
                        );
                        if axis == usize::from(two_pass) {
                            plan.steps.push(Step::Command(command));
                        }
                    }
                }
                Item::Run(run) => {
                    let run = &self.runs[run as usize];
                    if run.node != NONE && !self.nodes[run.node as usize].own {
                        continue;
                    }
                    if target != Some(run.target) {
                        target = Some(run.target);
                        plan.steps.push(Step::Target(run.target));
                    }
                    plan.steps.extend((run.start..run.end).map(Step::Command));
                }
            }
        }
    }
}

struct Packed {
    size: [u32; 2],
    cells: Vec<u32>,
}

/// Places `nodes` on one page or, past `max_size`, on several: the highest
/// first, each as far up as what is above it lets it go.
fn pack(nodes: &[u32], cells: &mut [Cell], max_size: u32) -> Vec<Packed> {
    let extent = |cells: &[Cell], node: u32| {
        let [left, top, right, bottom] = cells[node as usize].rect;
        [right - left, bottom - top]
    };
    let step = |side: u32| side.next_multiple_of(PAGE_STEP).min(max_size);
    let mut order = nodes.to_vec();
    order.sort_by_key(|&node| std::cmp::Reverse(extent(cells, node)[1]));
    let (mut area, mut widest) = (0, 0);
    for &node in nodes {
        let [width, height] = extent(cells, node);
        area += u64::from(width) * u64::from(height);
        widest = widest.max(width);
    }
    let width = step(widest.max((area as f64).sqrt() as u32));
    let mut pages: Vec<Packed> = Vec::new();
    // Where each stretch of the page's width starts, and how far down it is
    // taken.
    let mut taken: Vec<[u32; 2]> = Vec::new();
    for node in order {
        let [w, h] = extent(cells, node);
        let mut place = highest_place(&taken, w, width);
        if pages.is_empty() || place[1] + h > max_size {
            taken = vec![[0, 0]];
            place = [0, 0];
            pages.push(Packed {
                size: [0, 0],
                cells: Vec::new(),
            });
        }
        let page = pages.last_mut().expect("just pushed");
        let [x, y] = place;
        cells[node as usize].at = place;
        page.size = [page.size[0].max(x + w), page.size[1].max(y + h)];
        page.cells.push(node);

        let first = taken.partition_point(|&[start, _]| start < x);
        let past = taken.partition_point(|&[start, _]| start <= x + w);
        let after = taken[past - 1][1];
        let mut now = vec![[x, y + h]];
        if x + w < width {
            now.push([x + w, after]);
        }
        taken.splice(first..past, now);
    }
    for page in &mut pages {
        page.size = page.size.map(step);
    }
    pages
}

/// Where, at the start of a stretch, a box of width `w` goes the least far
/// down.
fn highest_place(taken: &[[u32; 2]], w: u32, width: u32) -> [u32; 2] {
    let places = taken.iter().enumerate().filter(|(_, [x, _])| x + w <= width);
    let depth = |(at, &[x, _]): (usize, &[u32; 2])| {
        let under = taken[at..].iter().take_while(|[start, _]| *start < x + w);
        [x, under.map(|&[_, y]| y).max().unwrap_or(0)]
    };
    places.map(depth).min_by_key(|&[_, y]| y).unwrap_or([0, 0])
}

/// How a draw reads an image pixel for pixel: at its own position, or that
/// upside down, moved by whole pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlacedRead {
    flipped: bool,
    offset: [f32; 2],
}

impl PlacedRead {
    /// The point of the image, in texel rows, that the draw reads at a
    /// position on the target.
    pub(crate) fn pixel(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let y = if self.flipped { -y } else { y };
        [x + self.offset[0], y + self.offset[1]]
    }

    /// Where on the target the part `rect` of the image lands: the left, top,
    /// right and bottom edge in device pixels.
    pub(crate) fn on_target(&self, [left, top, right, bottom]: Rect) -> [f32; 4] {
        let (top, bottom) = (top as f32 - self.offset[1], bottom as f32 - self.offset[1]);
        let (top, bottom) = if self.flipped { (-bottom, -top) } else { (top, bottom) };
        [left as f32 - self.offset[0], top, right as f32 - self.offset[0], bottom]
    }
}

/// How the command reads its image, of `size`, if that is pixel for pixel.
pub(crate) fn placed_read(command: &Command, size: [u32; 2]) -> Option<PlacedRead> {
    let (CommandType::ConvexFill { params } | CommandType::Triangles { params }) = &command.cmd_type else {
        return None;
    };
    let Params {
        shader_type: ShaderType::FillImage | ShaderType::TextureCopyUnclipped,
        paint_mat: mat,
        extent,
        ..
    } = params
    else {
        return None;
    };
    let whole = |v: f32| (v - v.round()).abs() < 1.0 / 1024.0;
    let straight = mat[0] == 1.0 && mat[1] == 0.0 && mat[4] == 0.0 && mat[5].abs() == 1.0;
    (straight && whole(mat[8]) && whole(mat[9]) && *extent == size.map(|side| side as f32)).then(|| PlacedRead {
        flipped: mat[5] < 0.0,
        offset: [mat[8].round(), mat[9].round()],
    })
}

fn clip_mask(command: &Command) -> Option<ImageId> {
    match &command.cmd_type {
        CommandType::ConvexFill { params }
        | CommandType::Stroke { params }
        | CommandType::Triangles { params }
        | CommandType::ConcaveFill {
            fill_params: params, ..
        }
        | CommandType::FinishBlur {
            fill_params: params, ..
        }
        | CommandType::StencilStroke { params1: params, .. } => params.clip_mask.map(|mask| mask.image),
        _ => None,
    }
}

/// Whether drawing transparent pixels leaves the target as it is.
fn ignores_transparent(operation: &CompositeOperationState) -> bool {
    let keeps = |factor| matches!(factor, BlendFactor::One | BlendFactor::OneMinusSrcAlpha);
    keeps(operation.dst_rgb) && keeps(operation.dst_alpha)
}

/// Whether drawing on transparent pixels can leave them otherwise.
fn adds_ink(operation: &CompositeOperationState) -> bool {
    let none = |factor| matches!(factor, BlendFactor::Zero | BlendFactor::DstAlpha);
    !(none(operation.src_rgb) && none(operation.src_alpha))
}

/// Whether a color matrix takes transparent pixels to transparent ones.
fn keeps_transparent(matrix: &[f32; 20]) -> bool {
    matrix[19] <= 0.0
}

/// How far along each axis a pass spreads what it reads, or `None` if it is
/// no kernel's.
fn filter_reach(filter: &ImageFilter, axis: usize) -> Option<[u32; 2]> {
    let along = |reach: f32| {
        let mut both = [0; 2];
        both[axis] = (reach.ceil().max(0.0) as u32).min(24);
        both
    };
    match filter {
        ImageFilter::GaussianBlur { sigma_x, sigma_y } => Some(along(3.0 * [*sigma_x, *sigma_y][axis].abs())),
        ImageFilter::Morphology { radius_x, radius_y, .. } => Some(along([*radius_x, *radius_y][axis])),
        _ => None,
    }
}

fn turned([left, top, right, bottom]: Rect, [_, height]: [u32; 2]) -> Rect {
    [left, height - bottom, right, height - top]
}

/// The part of an image of size `to` that `rect` of one of size `from` reaches
/// when the one is scaled to the other, filtering between pixels.
fn resampled([left, top, right, bottom]: Rect, from: [u32; 2], to: [u32; 2]) -> Rect {
    if from == to {
        return [left, top, right, bottom];
    }
    let scale = [0, 1].map(|axis| to[axis] as f32 / from[axis] as f32);
    let low = |edge: u32, axis: usize| ((edge as f32 - 1.0) * scale[axis]).floor() as u32;
    let high = |edge: u32, axis: usize| (((edge as f32 + 1.0) * scale[axis]).ceil() as u32).min(to[axis]);
    [low(left, 0), low(top, 1), high(right, 0), high(bottom, 1)]
}

fn spread([left, top, right, bottom]: Rect, [x, y]: [u32; 2], [width, height]: [u32; 2]) -> Rect {
    [
        left.saturating_sub(x),
        top.saturating_sub(y),
        right.saturating_add(x).min(width),
        bottom.saturating_add(y).min(height),
    ]
}

pub(crate) fn meet(a: Rect, b: Rect) -> Option<Rect> {
    let both = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (both[0] < both[2] && both[1] < both[3]).then_some(both)
}

/// The whole pixels of an image of `size` that the edges reach into.
pub(crate) fn round_out([left, top, right, bottom]: [f32; 4], [width, height]: [u32; 2]) -> Option<Rect> {
    // A float past either end saturates, and one that is no number is zero.
    let rect = [
        left.floor() as u32,
        top.floor() as u32,
        (right.ceil() as u32).min(width),
        (bottom.ceil() as u32).min(height),
    ];
    (rect[0] < rect[2] && rect[1] < rect[3]).then_some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Canvas, Color, LayerEffects, Paint, Path, RecordingRenderer};
    use rand::{rngs::StdRng, RngExt, SeedableRng};

    const SIZE: u32 = 256;

    struct Frame {
        commands: Vec<Command>,
        plan: Option<Plan>,
    }

    /// Plans what `draw` draws.
    fn planned(budget: u64, draw: impl FnOnce(&mut Canvas<RecordingRenderer>)) -> Frame {
        let renderer = RecordingRenderer::default();
        let (commands, verts) = (renderer.last_commands.clone(), renderer.last_verts.clone());
        let frame_local = renderer.frame_local.clone();
        let mut canvas = Canvas::new(renderer).unwrap();
        canvas.set_size(SIZE, SIZE, 1.0);
        canvas.set_filter_work_budget(u64::MAX);
        draw(&mut canvas);
        canvas.flush_to_output(());
        let commands = commands.take();
        let sizes = |image| {
            let info = canvas.images.info(image)?;
            Some([info.width() as u32, info.height() as u32])
        };
        let plan = plan(&commands, &verts.borrow(), &frame_local.borrow(), &sizes, 2048, budget);
        Frame { commands, plan }
    }

    fn square(canvas: &mut Canvas<RecordingRenderer>, x: f32, y: f32) {
        let mut path = Path::new();
        path.rect(x, y, 20.0, 20.0);
        canvas.fill_path(&path, &Paint::color(Color::black()));
    }

    fn passes(plan: &Plan) -> usize {
        let opens = |step: &&Step| matches!(step, Step::Page(_) | Step::Target(_));
        plan.steps.iter().filter(opens).count()
    }

    /// A blur's cells hold what was drawn, and then as far as it reaches.
    #[test]
    fn a_cell_is_as_large_as_what_it_holds() {
        let blur = LayerEffects::new().with_filters(&[ImageFilter::gaussian_blur(2.0)]);
        let plan = planned(PAGE_BUDGET, |canvas| {
            assert!(canvas.begin_layer(&blur));
            square(canvas, 100.0, 40.0);
            canvas.end_layer();
        })
        .plan
        .unwrap();
        let extents: Vec<_> = plan
            .cells
            .iter()
            .map(|cell| [cell.rect[2] - cell.rect[0], cell.rect[3] - cell.rect[1]])
            .collect();
        // The square's edges have a fringe.
        assert_eq!(extents, [[22, 22], [34, 22], [34, 34]]);
        assert_eq!(passes(&plan), 4);
    }

    /// The frame has nothing to plan without a layer, or without a budget.
    #[test]
    fn a_frame_with_nothing_to_share_has_no_plan() {
        assert!(planned(PAGE_BUDGET, |canvas| square(canvas, 0.0, 0.0)).plan.is_none());
        let faded = LayerEffects::new().with_opacity(0.5);
        let layer = |canvas: &mut Canvas<RecordingRenderer>| {
            assert!(canvas.begin_layer(&faded));
            square(canvas, 0.0, 0.0);
            canvas.end_layer();
        };
        assert!(planned(0, layer).plan.is_none());
        assert!(planned(PAGE_BUDGET, layer).plan.is_some());
    }

    /// Whatever the layers, no cell overlaps another or leaves its page, a
    /// group's cells stay within the budget, a cell is drawn before it is
    /// read, and what draws on the screen does so in the order recorded.
    #[test]
    fn plans_of_random_layers_hold_together() {
        for seed in 0..200 {
            let budget = [1 << 16, 1 << 18, PAGE_BUDGET][seed as usize % 3];
            let mut rng = StdRng::seed_from_u64(seed);
            let frame = planned(budget, |canvas| random_layers(canvas, &mut rng));
            if let Some(plan) = &frame.plan {
                check(seed, &frame.commands, plan, budget);
            }
        }
    }

    fn random_layers(canvas: &mut Canvas<RecordingRenderer>, rng: &mut StdRng) {
        let mut open = 0;
        for _ in 0..80 {
            match rng.random_range(0..5) {
                0 | 1 if open < 5 => {
                    let mut filters = Vec::new();
                    for _ in 0..rng.random_range(0..3) {
                        filters.push(match rng.random_range(0..3) {
                            0 => ImageFilter::brightness(0.5),
                            1 => ImageFilter::Offset { dx: 3.0, dy: -9.0 },
                            _ => ImageFilter::gaussian_blur(rng.random_range(0.5..20.0)),
                        });
                    }
                    let effects = LayerEffects::new().with_opacity(0.5).with_filters(&filters);
                    open += u32::from(canvas.begin_layer(&effects));
                }
                2 if open > 0 => {
                    canvas.end_layer();
                    open -= 1;
                }
                _ => square(canvas, rng.random_range(-30.0..260.0), rng.random_range(-30.0..260.0)),
            }
        }
        for _ in 0..open {
            canvas.end_layer();
        }
    }

    fn check(seed: u64, commands: &[Command], plan: &Plan, budget: u64) {
        let placed = || plan.cells.iter().filter(|cell| cell.page != NONE);
        for (at, a) in placed().enumerate() {
            let on_page = |cell: &Cell| {
                let [left, top, right, bottom] = cell.rect;
                let [x, y] = cell.at;
                [x, y, x + right - left, y + bottom - top]
            };
            let [_, _, right, bottom] = on_page(a);
            let [width, height] = plan.pages[a.page as usize].size;
            assert!(right <= width && bottom <= height, "seed {seed}: {a:?} leaves its page");
            for b in placed().skip(at + 1).filter(|b| b.page == a.page) {
                assert_eq!(
                    meet(on_page(a), on_page(b)),
                    None,
                    "seed {seed}: {a:?} and {b:?} overlap"
                );
            }
        }
        let groups = plan
            .pages
            .iter()
            .map(|page| page.group)
            .max()
            .map_or(0, |last| last + 1);
        for group in 0..groups {
            let bytes: u64 = placed()
                .filter(|cell| plan.pages[cell.page as usize].group == group)
                .map(|cell| 4 * u64::from(cell.rect[2] - cell.rect[0]) * u64::from(cell.rect[3] - cell.rect[1]))
                .sum();
            assert!(
                bytes <= budget,
                "seed {seed}: group {group} takes {bytes} bytes of {budget}"
            );
        }

        let mut drawn = vec![false; plan.pages.len()];
        let (mut page, mut on_screen, mut last) = (NONE, false, None);
        for step in &plan.steps {
            let mut read = |cell: u32, page: u32| {
                if let Some(cell) = plan.cells.get(cell as usize).filter(|cell| cell.page != NONE) {
                    assert!(
                        cell.page != page && drawn[cell.page as usize],
                        "seed {seed}: {step:?} reads a page before it is drawn"
                    );
                }
            };
            match *step {
                Step::Page(next) => {
                    (page, on_screen) = (next, false);
                    drawn[next as usize] = true;
                }
                Step::Target(target) => (page, on_screen) = (NONE, target == RenderTarget::Screen),
                Step::Cell(cell) => assert_eq!(plan.cells[cell as usize].page, page, "seed {seed}"),
                Step::Filter { source, target, .. } => {
                    read(source, page);
                    assert_eq!(plan.cells[target as usize].page, page, "seed {seed}");
                }
                Step::Command(index) => {
                    read(plan.reads[index as usize], page);
                    if on_screen && commands[index as usize].image.is_some() {
                        assert!(last < Some(index), "seed {seed}: {index} is drawn after {last:?}");
                        last = Some(index);
                    }
                }
            }
        }
    }
}
