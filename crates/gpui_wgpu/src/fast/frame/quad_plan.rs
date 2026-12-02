//! Which fragment programs draw a batch of quads, and whether a batch of
//! images needs the program with the rounded-corner and grayscale code.
//!
//! `fs_quad` is one program for every quad (dashed borders, elliptical inner
//! edges, patterns, Oklab gradients). A GPU whose compiler flattens branches
//! runs all of it for every pixel, so `shaders.wgsl` has two small programs
//! for the two common kinds of quad as the renderer receives them (after
//! `Window::insert_quad` split a rounded or bordered quad into an interior
//! and four strips):
//!
//! - FLAT: no rounded corner and no border, a solid or sRGB linear gradient
//!   background. `fs_quad_flat`.
//! - SHAPED: a rounded corner and/or a border, the border solid with all four
//!   widths equal (zero included), the same backgrounds. `fs_quad_shaped`.
//! - COMPLEX: everything else (a dashed border, unequal widths, a pattern, an
//!   Oklab gradient): `fs_quad`, the complete program.
//!
//! The vertex shaders (`vs_quad_flat`, `vs_quad_shaped`) cull every quad that
//! is not of their class, by the rules of `is_flat_quad` and
//! `is_simple_shaped_quad`; [`class_of`] is those rules in Rust, and a test
//! draws quads of every kind through each program to see that the two agree.
//!
//! A batch of quads is then drawn ([`plan`]):
//!
//! - with no COMPLEX quad in it, and when its FLAT quads can be drawn before
//!   its SHAPED ones without a pixel changing, over the batch's whole
//!   instance range with the flat program and then with the shaped one (each
//!   culls the other's quads), skipping the one with nothing to draw;
//! - otherwise once, with `fs_quad`.
//!
//! The two orders differ for a pixel only where a FLAT quad overlaps a SHAPED
//! quad that comes before it in the batch: drawn in the batch's order the FLAT
//! one is on top, flat first it is below. So a batch is not separable when
//! the visible area of a FLAT quad overlaps the visible area (its bounds
//! within its content mask) of an earlier SHAPED one. A rounded quad's strips
//! are masked to thin strips, and they do not overlap its interior.
//!
//! Quads that draw nothing in the quad pass play no part in the plan: an
//! opaque rectangle in a scene that has an opaque pass (the vertex shaders
//! cull it), and a quad with no visible area on the surface.

use std::cell::RefCell;

use gpui::{BorderStyle, PolychromeSprite, Quad};

/// Left, top, right and bottom edges, in pixels.
type Rect = [f32; 4];

/// The class of a quad, by the rules of `shaders.wgsl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuadClass {
    Flat,
    Shaped,
    Complex,
}

/// What makes a quad COMPLEX, the first that applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Complexity {
    /// A pattern background.
    Pattern,
    /// A gradient interpolated in Oklab.
    Oklab,
    /// A dashed border, on a quad with a rounded corner or a border.
    Dashed,
    /// Border widths that are not all the same.
    UnequalWidths,
}

fn has_rounded_corners(quad: &Quad) -> bool {
    let radii = &quad.corner_radii;
    radii.top_left.0 != 0.
        || radii.top_right.0 != 0.
        || radii.bottom_right.0 != 0.
        || radii.bottom_left.0 != 0.
}

fn has_border(quad: &Quad) -> bool {
    let widths = &quad.border_widths;
    widths.top.0 != 0. || widths.right.0 != 0. || widths.bottom.0 != 0. || widths.left.0 != 0.
}

/// `is_shaped` of `shaders.wgsl`.
fn is_shaped(quad: &Quad) -> bool {
    has_rounded_corners(quad) || has_border(quad)
}

/// `has_equal_border_widths` of `shaders.wgsl`.
fn has_equal_border_widths(quad: &Quad) -> bool {
    let widths = &quad.border_widths;
    widths.top.0 == widths.right.0
        && widths.right.0 == widths.bottom.0
        && widths.bottom.0 == widths.left.0
}

/// `is_opaque_rectangle` of `shaders.wgsl`: what the opaque pass draws.
pub(crate) fn is_opaque_rectangle(quad: &Quad) -> bool {
    quad.background
        .as_solid()
        .is_some_and(|solid| solid.a >= 1.0)
        && !is_shaped(quad)
}

/// Why `quad` is COMPLEX, `None` when the flat or the shaped program draws it:
/// the negation of `is_plain_background` and, for a quad with a rounded
/// corner or a border, of its solid border of equal widths.
pub(crate) fn complexity(quad: &Quad) -> Option<Complexity> {
    let background = &quad.background;
    if background.is_pattern() {
        return Some(Complexity::Pattern);
    }
    if background.as_solid().is_none() && !background.is_srgb_interpolated() {
        return Some(Complexity::Oklab);
    }
    if is_shaped(quad) {
        if quad.border_style != BorderStyle::Solid {
            return Some(Complexity::Dashed);
        }
        if !has_equal_border_widths(quad) {
            return Some(Complexity::UnequalWidths);
        }
    }
    None
}

/// The class of `quad`: `is_flat_quad`, `is_simple_shaped_quad` and neither.
pub(crate) fn class_of(quad: &Quad) -> QuadClass {
    match complexity(quad) {
        Some(_) => QuadClass::Complex,
        None if is_shaped(quad) => QuadClass::Shaped,
        None => QuadClass::Flat,
    }
}

/// What a batch of quads is drawn with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QuadPlan {
    /// No quad of the batch is drawn by the quad pass.
    #[default]
    Nothing,
    /// Only the flat program.
    Flat,
    /// Only the shaped program.
    Shaped,
    /// The flat program over the whole batch, then the shaped program.
    FlatThenShaped,
    /// The complete program, `fs_quad`, once.
    Complete(Fallback),
}

/// Why a batch is drawn with the complete program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// A COMPLEX quad is in it.
    Complex,
    /// A FLAT quad overlaps an earlier SHAPED one, so the two programs
    /// cannot draw it in order.
    Overlap,
    /// The test-only switch.
    #[cfg(all(test, feature = "test-support"))]
    Forced,
}

/// A rectangle's area is what is left of `quad`'s bounds within its content
/// mask and the surface: `None` when the quad draws nothing there.
fn visible_rect(quad: &Quad, surface: Rect) -> Option<Rect> {
    let bounds = &quad.bounds;
    let mask = &quad.content_mask.bounds;
    let left = bounds.origin.x.0.max(mask.origin.x.0).max(surface[0]);
    let top = bounds.origin.y.0.max(mask.origin.y.0).max(surface[1]);
    let right = (bounds.origin.x.0 + bounds.size.width.0)
        .min(mask.origin.x.0 + mask.size.width.0)
        .min(surface[2]);
    let bottom = (bounds.origin.y.0 + bounds.size.height.0)
        .min(mask.origin.y.0 + mask.size.height.0)
        .min(surface[3]);
    (right > left && bottom > top).then_some([left, top, right, bottom])
}

/// The class and the visible area of `quad` if the quad pass draws anything of
/// it: not an opaque rectangle the opaque pass draws (`opaque_pass`: the scene
/// has one), and not a quad outside its content mask or the surface.
fn drawn(quad: &Quad, opaque_pass: bool, surface: Rect) -> Option<(QuadClass, Rect)> {
    if opaque_pass && is_opaque_rectangle(quad) {
        return None;
    }
    let rect = visible_rect(quad, surface)?;
    Some((class_of(quad), rect))
}

fn overlap(a: Rect, b: Rect) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

#[cfg(all(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Force {
    #[default]
    Off,
    /// Every batch is drawn with the complete program, every image batch with
    /// its complete one: the reference of the A/B tests.
    Complete,
    /// Every batch with the flat program alone (the others' quads are
    /// culled).
    Flat,
    /// ... the shaped program alone.
    Shaped,
    /// Every batch with the flat program and then the shaped one, whether
    /// the plan would or not: a negative control for the overlap rule (a
    /// batch with a complex quad or an overlap draws wrongly).
    Split,
}

#[cfg(all(test, feature = "test-support"))]
thread_local! {
    /// Tests: what this thread's frames are drawn with, instead of the plan.
    pub(crate) static FORCE: std::cell::Cell<Force> = const { std::cell::Cell::new(Force::Off) };
}

#[cfg(test)]
thread_local! {
    /// Tests: the plan of every batch of quads recorded on this thread, and
    /// whether every image batch was drawn with the simple program.
    pub(crate) static PLANNED: RefCell<Vec<QuadPlan>> = const { RefCell::new(Vec::new()) };
    pub(crate) static SIMPLE_SPRITES: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
}

/// Plans how to draw `quads`, a batch of the scene `viewport` is the size of
/// the target of (`opaque_pass`: the scene has an opaque pass, which is
/// every scene but the content of a rounded clip scope).
pub(crate) fn plan(quads: &[Quad], opaque_pass: bool, viewport: (u32, u32)) -> QuadPlan {
    let plan = plan_batch(quads, opaque_pass, viewport);
    #[cfg(test)]
    PLANNED.with(|planned| planned.borrow_mut().push(plan));
    plan
}

fn plan_batch(quads: &[Quad], opaque_pass: bool, viewport: (u32, u32)) -> QuadPlan {
    #[cfg(all(test, feature = "test-support"))]
    match FORCE.with(std::cell::Cell::get) {
        Force::Off => {}
        Force::Complete => return QuadPlan::Complete(Fallback::Forced),
        Force::Flat => return QuadPlan::Flat,
        Force::Shaped => return QuadPlan::Shaped,
        Force::Split => return QuadPlan::FlatThenShaped,
    }
    let surface = [0., 0., viewport.0 as f32, viewport.1 as f32];
    let (mut flat, mut shaped) = (false, false);
    for quad in quads {
        match drawn(quad, opaque_pass, surface) {
            None => {}
            Some((QuadClass::Flat, _)) => flat = true,
            Some((QuadClass::Shaped, _)) => shaped = true,
            Some((QuadClass::Complex, _)) => return QuadPlan::Complete(Fallback::Complex),
        }
    }
    match (flat, shaped) {
        (false, false) => QuadPlan::Nothing,
        (true, false) => QuadPlan::Flat,
        (false, true) => QuadPlan::Shaped,
        (true, true) if separable(quads, opaque_pass, surface) => QuadPlan::FlatThenShaped,
        (true, true) => QuadPlan::Complete(Fallback::Overlap),
    }
}

/// Whether no FLAT quad of `quads` overlaps an earlier SHAPED one.
///
/// The SHAPED quads seen so far go in a grid of cells, each with the
/// rectangles that touch it, so a FLAT quad is only compared with the SHAPED
/// ones near it: a frame has hundreds of each, and this runs every frame.
fn separable(quads: &[Quad], opaque_pass: bool, surface: Rect) -> bool {
    thread_local! {
        static SCRATCH: RefCell<Grid> = const { RefCell::new(Grid::new()) };
    }
    SCRATCH.with(|grid| {
        let mut grid = grid.borrow_mut();
        grid.reset(surface);
        for quad in quads {
            match drawn(quad, opaque_pass, surface) {
                Some((QuadClass::Shaped, rect)) => grid.insert(rect),
                Some((QuadClass::Flat, rect)) if grid.overlaps(rect) => return false,
                _ => {}
            }
        }
        true
    })
}

/// A uniform grid of the rectangles inserted since the last `reset`.
struct Grid {
    rects: Vec<Rect>,
    /// The first entry of each cell's list, or `NONE`.
    heads: Vec<u32>,
    /// A rectangle's index and the next entry of the cell's list.
    entries: Vec<(u32, u32)>,
    cell: f32,
    columns: usize,
    rows: usize,
}

const NONE: u32 = u32::MAX;

impl Grid {
    const fn new() -> Self {
        Self {
            rects: Vec::new(),
            heads: Vec::new(),
            entries: Vec::new(),
            cell: 64.,
            columns: 0,
            rows: 0,
        }
    }

    /// Empties the grid for rectangles within `surface`.
    fn reset(&mut self, surface: Rect) {
        // About 64 pixels a cell, and no more than 48 cells a side.
        self.cell = 64f32.max((surface[2].max(surface[3]) / 48.).ceil());
        self.columns = ((surface[2] / self.cell).ceil() as usize).max(1);
        self.rows = ((surface[3] / self.cell).ceil() as usize).max(1);
        self.rects.clear();
        self.entries.clear();
        self.heads.clear();
        self.heads.resize(self.columns * self.rows, NONE);
    }

    /// The cells `rect` touches: columns and rows, end exclusive.
    fn cells(&self, rect: Rect) -> ([usize; 2], [usize; 2]) {
        let span = |low: f32, high: f32, count: usize| {
            let first = ((low / self.cell) as usize).min(count - 1);
            let end = ((high / self.cell).ceil() as usize).clamp(first + 1, count);
            [first, end]
        };
        (
            span(rect[0], rect[2], self.columns),
            span(rect[1], rect[3], self.rows),
        )
    }

    fn insert(&mut self, rect: Rect) {
        let index = self.rects.len() as u32;
        self.rects.push(rect);
        let (columns, rows) = self.cells(rect);
        for row in rows[0]..rows[1] {
            for column in columns[0]..columns[1] {
                let head = &mut self.heads[row * self.columns + column];
                self.entries.push((index, *head));
                *head = self.entries.len() as u32 - 1;
            }
        }
    }

    /// Whether `rect` overlaps a rectangle inserted.
    fn overlaps(&self, rect: Rect) -> bool {
        let (columns, rows) = self.cells(rect);
        for row in rows[0]..rows[1] {
            for column in columns[0]..columns[1] {
                let mut next = self.heads[row * self.columns + column];
                while next != NONE {
                    let (index, after) = self.entries[next as usize];
                    if overlap(self.rects[index as usize], rect) {
                        return true;
                    }
                    next = after;
                }
            }
        }
        false
    }
}

/// Whether every sprite of a batch is plain, as `vs_poly_sprite` decides it
/// (`SIMPLE_PRIMITIVE_FLAG`): not rounded and in color, which is all
/// `fs_poly_sprite_simple` does. A batch with any other sprite is drawn whole
/// with `fs_poly_sprite`: no reordering, no splitting.
pub(crate) fn sprites_are_simple(sprites: &[PolychromeSprite]) -> bool {
    #[cfg(all(test, feature = "test-support"))]
    if FORCE.with(std::cell::Cell::get) != Force::Off {
        return false;
    }
    let simple = all_simple(sprites);
    #[cfg(test)]
    SIMPLE_SPRITES.with(|log| log.borrow_mut().push(simple));
    simple
}

/// [`sprites_are_simple`] without the test hooks.
pub(crate) fn all_simple(sprites: &[PolychromeSprite]) -> bool {
    sprites.iter().all(|sprite| {
        let radii = &sprite.corner_radii;
        !sprite.grayscale.as_bool()
            && radii.top_left.0 == 0.
            && radii.top_right.0 == 0.
            && radii.bottom_right.0 == 0.
            && radii.bottom_left.0 == 0.
    })
}

#[cfg(test)]
pub(crate) mod tests;
