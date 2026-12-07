use std::path::{Path, PathBuf};
use std::sync::Arc;

use mlua::Function;
use tiny_skia::{
    FillRule, FilterQuality, Paint, Path as SkPath, PathBuilder, Pattern, Pixmap, Rect, SpreadMode,
    Transform,
};

use crate::{font, svg};

const ICON_GAP: f32 = 6.0;

// ---------- Tipos ----------

#[derive(Clone, Copy, PartialEq)]
pub enum Dim {
    Auto,
    Px(f32),
    Fill,
    Percent(f32),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Justify {
    Start,
    Center,
    End,
    SpaceBetween,
}

#[derive(Clone, Copy, PartialEq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Row,
    Column,
    Stack,
}

#[derive(Clone, Copy, Default)]
pub struct Spacing {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Spacing {
    pub const fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }

    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }
}

// ---------- Posicionamiento absoluto ----------

#[derive(Clone, Copy, PartialEq)]
pub enum Offset {
    Px(f32),
    Percent(f32),
}

impl Offset {
    fn resolve(self, total: f32) -> f32 {
        match self {
            Offset::Px(value) => value,
            Offset::Percent(fraction) => total * fraction,
        }
    }
}

pub struct AbsoluteNode {
    pub node: Box<Node>,
    pub top: Option<Offset>,
    pub right: Option<Offset>,
    pub bottom: Option<Offset>,
    pub left: Option<Offset>,
    pub z_index: i32,
}

pub struct Container {
    pub kind: Kind,
    pub width: Dim,
    pub height: Dim,
    pub gap: f32,
    pub padding: Spacing,
    pub margin: Spacing,
    pub background: Option<[u8; 4]>,
    pub radius: f32,
    pub clip: bool,
    pub align: Align,
    pub justify: Justify,
    pub children: Vec<Node>,
}

pub struct Button {
    pub text: String,
    pub size: f32,
    pub font: String,
    pub text_measured: (f32, f32),
    pub icon: Option<PathBuf>,
    pub icon_size: f32,
    pub width: Dim,
    pub height: Dim,
    pub padding: f32,
    pub text_align: TextAlign,
    pub radius: f32,
    pub color: [u8; 4],
    pub hover_color: [u8; 4],
    pub pressed_color: [u8; 4],
    pub text_color: [u8; 4],
    pub command: Option<String>,
    pub on_click: Option<Function>,
    pub on_right_click: Option<Function>,
    pub drag_index: Option<usize>,
    pub tooltip: Option<String>,
    pub children: Vec<Node>,
}

pub struct SvgNode {
    pub path: PathBuf,
    pub width: Dim,
    pub height: Dim,
    pub color: Option<[u8; 4]>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ImageFit {
    Cover,
    Contain,
    Stretch,
}

pub struct ImageNode {
    pub pixmap: Arc<Pixmap>,
    pub width: Dim,
    pub height: Dim,
    pub fit: ImageFit,
}

pub struct Grid {
    pub columns: usize,
    pub cell_width: Option<f32>,
    pub cell_height: Option<f32>,
    pub column_gap: f32,
    pub row_gap: f32,
    pub width: Dim,
    pub height: Dim,
    pub padding: Spacing,
    pub margin: Spacing,
    pub children: Vec<Node>,
}

pub struct ScrollView {
    pub id: String,
    pub width: Dim,
    pub height: Dim,
    pub scroll_y: f32,
    pub background: Option<[u8; 4]>,
    pub radius: f32,
    pub padding: Spacing,
    pub child: Box<Node>,
}

pub struct TextField {
    pub id: String,
    pub value: String,
    pub placeholder: String,
    pub width: Dim,
    pub height: Dim,
    pub size: f32,
    pub padding: f32,
    pub radius: f32,
    pub background: [u8; 4],
    pub border_color: [u8; 4],
    pub text_color: [u8; 4],
    pub placeholder_color: [u8; 4],
    pub cursor_color: [u8; 4],
}

pub struct TooltipNode {
    pub text: String,
    pub anchor_x: Option<f32>,
    pub anchor_y: Option<f32>,
    pub size: f32,
    pub font: String,
    pub padding_x: f32,
    pub padding_y: f32,
    pub radius: f32,
    pub arrow_width: f32,
    pub arrow_height: f32,
    pub background: [u8; 4],
    pub text_color: [u8; 4],
}

pub struct PendingTooltip {
    pub text: String,
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub size: f32,
    pub font: String,
    pub padding_x: f32,
    pub padding_y: f32,
    pub radius: f32,
    pub arrow_width: f32,
    pub arrow_height: f32,
    pub background: [u8; 4],
    pub text_color: [u8; 4],
}

pub enum Node {
    Text {
        text: String,
        size: f32,
        color: [u8; 4],
        font: String,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
        align: TextAlign,
        measured: (f32, f32),
    },
    Container(Container),
    Spacer {
        size: Option<f32>,
    },
    Button(Button),
    Svg(SvgNode),
    Image(ImageNode),
    Grid(Grid),
    ScrollView(ScrollView),
    TextField(TextField),
    Tooltip(TooltipNode),
    Absolute(AbsoluteNode),
}

impl Node {
    pub fn dims(&self) -> (Dim, Dim) {
        match self {
            Node::Container(c) => (c.width, c.height),
            Node::Button(b) => (b.width, b.height),
            Node::Svg(s) => (s.width, s.height),
            Node::Image(image) => (image.width, image.height),
            Node::Grid(grid) => (grid.width, grid.height),
            Node::ScrollView(scroll) => (scroll.width, scroll.height),
            Node::TextField(field) => (field.width, field.height),
            Node::Tooltip(_) => (Dim::Auto, Dim::Auto),
            Node::Absolute(absolute) => absolute.node.dims(),
            _ => (Dim::Auto, Dim::Auto),
        }
    }

    pub fn is_absolute(&self) -> bool {
        matches!(self, Node::Absolute(_))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn text(
        text: String,
        size: f32,
        color: [u8; 4],
        font: String,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
        align: TextAlign,
    ) -> Node {
        let measured = font::measure_styled(&text, size, &font, weight, italic, letter_spacing);

        Node::Text {
            text,
            size,
            color,
            font,
            weight,
            italic,
            letter_spacing,
            align,
            measured,
        }
    }
}

// ---------- Interacción ----------

#[derive(Clone)]
pub struct Hit {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub command: Option<String>,
    pub on_click: Option<Function>,
    pub on_right_click: Option<Function>,
    pub drag_index: Option<usize>,
}

impl Hit {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        let (px, py) = (px as f32, py as f32);

        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone)]
pub struct TextFieldHit {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl TextFieldHit {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        let (px, py) = (px as f32, py as f32);

        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone)]
pub struct ScrollHit {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub content_height: f32,
    pub scroll_y: f32,
}

impl ScrollHit {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        let (px, py) = (px as f32, py as f32);

        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

pub struct DrawCtx {
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    pub hits: Vec<Hit>,
    pub text_fields: Vec<TextFieldHit>,
    pub scroll_areas: Vec<ScrollHit>,
    pub focused_text: Option<String>,
    pub dragging_hit: Option<usize>,
    pub drag_pointer_x: Option<f32>,
    pub drag_target_slot: Option<usize>,
    pub pending_tooltip: Option<PendingTooltip>,
}

// ---------- Colores ----------

pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let s = s.trim().to_lowercase();

    match s.as_str() {
        "transparent" | "none" => return Some([0, 0, 0, 0]),
        _ => {}
    }

    let h = s.strip_prefix('#')?;

    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();

    match h.len() {
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

// ---------- Resolver tamaños ----------

fn resolve(dim: Dim, avail: Option<f32>, natural: f32) -> f32 {
    match dim {
        Dim::Auto => natural,
        Dim::Px(v) => v,
        Dim::Fill => avail.unwrap_or(natural),
        Dim::Percent(p) => avail.map(|a| a * p).unwrap_or(natural),
    }
}

fn resolve_total(dim: Dim, avail: Option<f32>, natural_box: f32, margin: f32) -> f32 {
    match dim {
        Dim::Auto => natural_box + margin,
        Dim::Px(v) => v + margin,
        Dim::Fill => avail.unwrap_or(natural_box + margin),
        Dim::Percent(p) => avail.map(|a| a * p).unwrap_or(natural_box + margin),
    }
}

fn dim_hint(dim: Dim, avail: Option<f32>) -> Option<f32> {
    match dim {
        Dim::Auto => None,
        Dim::Px(v) => Some(v),
        Dim::Fill => avail,
        Dim::Percent(p) => avail.map(|a| a * p),
    }
}

fn dim_alloc(dim: Dim, allotted: f32) -> Option<f32> {
    match dim {
        Dim::Auto => None,
        Dim::Px(v) => Some(v),
        Dim::Fill | Dim::Percent(_) => Some(allotted),
    }
}

// ---------- Medición ----------

struct ButtonLayout {
    icon: Option<(f32, f32)>,
    text: (f32, f32),
    content_w: f32,
    content_h: f32,
}

fn button_layout(b: &Button) -> ButtonLayout {
    if !b.children.is_empty() {
        let mut w: f32 = 0.0;
        let mut h: f32 = 0.0;

        for child in b.children.iter().filter(|child| !child.is_absolute()) {
            let (cw, ch) = measure(child);
            w = w.max(cw);
            h += ch;
        }

        return ButtonLayout {
            icon: None,
            text: (0.0, 0.0),
            content_w: w,
            content_h: h,
        };
    }

    let text = b.text_measured;

    let icon = b
        .icon
        .as_ref()
        .map(|p| svg::size_for(p, None, Some(b.icon_size)));

    let mut w = text.0;
    let mut h = text.1;

    if let Some((iw, ih)) = icon {
        w += iw;
        h = h.max(ih);

        if !b.text.is_empty() {
            w += ICON_GAP;
        }
    }

    ButtonLayout {
        icon,
        text,
        content_w: w,
        content_h: h,
    }
}

fn extent(node: &Node, horizontal: bool) -> (f32, f32) {
    match node {
        Node::Spacer { size } => (size.unwrap_or(0.0), 0.0),
        other => {
            let (w, h) = measure(other);

            if horizontal { (w, h) } else { (h, w) }
        }
    }
}

fn content_size(c: &Container) -> (f32, f32) {
    match c.kind {
        Kind::Row | Kind::Column => {
            let horizontal = c.kind == Kind::Row;

            let mut main = 0.0;
            let mut cross: f32 = 0.0;
            let mut count = 0usize;

            for child in c.children.iter().filter(|child| !child.is_absolute()) {
                let (m, x) = extent(child, horizontal);
                main += m;
                cross = cross.max(x);
                count += 1;
            }

            main += c.gap * count.saturating_sub(1) as f32;

            if horizontal {
                (main, cross)
            } else {
                (cross, main)
            }
        }

        Kind::Stack => {
            let mut w: f32 = 0.0;
            let mut h: f32 = 0.0;

            for child in &c.children {
                if matches!(child, Node::Spacer { .. }) || child.is_absolute() {
                    continue;
                }

                let (cw, ch) = measure(child);
                w = w.max(cw);
                h = h.max(ch);
            }

            (w, h)
        }
    }
}

fn grid_cell_size(grid: &Grid) -> (f32, f32) {
    let mut cell_w = grid.cell_width.unwrap_or(0.0);
    let mut cell_h = grid.cell_height.unwrap_or(0.0);

    if grid.cell_width.is_none() || grid.cell_height.is_none() {
        for child in grid.children.iter().filter(|child| !child.is_absolute()) {
            let (w, h) = measure(child);

            if grid.cell_width.is_none() {
                cell_w = cell_w.max(w);
            }

            if grid.cell_height.is_none() {
                cell_h = cell_h.max(h);
            }
        }
    }

    (cell_w, cell_h)
}

fn grid_content_size(grid: &Grid) -> (f32, f32) {
    let flow_count = grid
        .children
        .iter()
        .filter(|child| !child.is_absolute())
        .count();

    if flow_count == 0 {
        return (0.0, 0.0);
    }

    let columns = grid.columns.max(1).min(flow_count);
    let rows = flow_count.div_ceil(columns);
    let (cell_w, cell_h) = grid_cell_size(grid);

    let width = columns as f32 * cell_w + columns.saturating_sub(1) as f32 * grid.column_gap;

    let height = rows as f32 * cell_h + rows.saturating_sub(1) as f32 * grid.row_gap;

    (width, height)
}

fn scroll_content_size(scroll: &ScrollView) -> (f32, f32) {
    measure(&scroll.child)
}

pub fn measure_in(node: &Node, aw: Option<f32>, ah: Option<f32>) -> (f32, f32) {
    match node {
        Node::Text { measured, .. } => *measured,

        Node::Spacer { .. } => (0.0, 0.0),

        Node::Absolute(_) => (0.0, 0.0),

        Node::Tooltip(_) => (0.0, 0.0),

        Node::Button(b) => {
            let l = button_layout(b);

            (
                resolve(b.width, aw, l.content_w + 2.0 * b.padding),
                resolve(b.height, ah, l.content_h + 2.0 * b.padding),
            )
        }

        Node::Svg(s) => svg::size_for(&s.path, dim_hint(s.width, aw), dim_hint(s.height, ah)),

        Node::Image(image) => (
            resolve(image.width, aw, image.pixmap.width() as f32),
            resolve(image.height, ah, image.pixmap.height() as f32),
        ),

        Node::Container(c) => {
            let (cw, ch) = content_size(c);

            (
                resolve_total(
                    c.width,
                    aw,
                    cw + c.padding.horizontal(),
                    c.margin.horizontal(),
                ),
                resolve_total(c.height, ah, ch + c.padding.vertical(), c.margin.vertical()),
            )
        }

        Node::Grid(grid) => {
            let (cw, ch) = grid_content_size(grid);

            (
                resolve_total(
                    grid.width,
                    aw,
                    cw + grid.padding.horizontal(),
                    grid.margin.horizontal(),
                ),
                resolve_total(
                    grid.height,
                    ah,
                    ch + grid.padding.vertical(),
                    grid.margin.vertical(),
                ),
            )
        }

        Node::ScrollView(scroll) => {
            let (cw, ch) = scroll_content_size(scroll);

            (
                resolve(scroll.width, aw, cw),
                resolve(scroll.height, ah, ch),
            )
        }

        Node::TextField(field) => {
            let text = if field.value.is_empty() {
                &field.placeholder
            } else {
                &field.value
            };

            let measured = font::measure(text, field.size);

            (
                resolve(field.width, aw, measured.0 + field.padding * 2.0),
                resolve(field.height, ah, measured.1 + field.padding * 2.0),
            )
        }
    }
}

pub fn measure(node: &Node) -> (f32, f32) {
    measure_in(node, None, None)
}

// ---------- Dibujo ----------

pub fn draw_root(node: &Node, pm: &mut Pixmap, w: f32, h: f32, ctx: &mut DrawCtx) {
    let (dw, dh) = node.dims();
    let (mw, mh) = measure_in(node, Some(w), Some(h));

    let rw = if dw == Dim::Auto { w } else { mw };
    let rh = if dh == Dim::Auto { h } else { mh };

    draw(node, pm, 0.0, 0.0, rw, rh, ctx);

    if let Some(tip) = ctx.pending_tooltip.take() {
        draw_tooltip_callout(
            pm,
            &tip.text,
            tip.anchor_x,
            tip.anchor_y,
            tip.size,
            &tip.font,
            tip.padding_x,
            tip.padding_y,
            tip.radius,
            tip.arrow_width,
            tip.arrow_height,
            tip.background,
            tip.text_color,
        );
    }
}

pub fn draw(node: &Node, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, ctx: &mut DrawCtx) {
    match node {
        Node::Spacer { .. } => {}

        Node::Absolute(absolute) => {
            draw(&absolute.node, pm, x, y, w, h, ctx);
        }

        Node::Tooltip(tip) => {
            let anchor_x = tip.anchor_x.unwrap_or(x + w * 0.5);
            let anchor_y = tip.anchor_y.unwrap_or(y);

            draw_tooltip_callout(
                pm,
                &tip.text,
                anchor_x,
                anchor_y,
                tip.size,
                &tip.font,
                tip.padding_x,
                tip.padding_y,
                tip.radius,
                tip.arrow_width,
                tip.arrow_height,
                tip.background,
                tip.text_color,
            );
        }

        Node::Text {
            text,
            size,
            color,
            font,
            weight,
            italic,
            letter_spacing,
            align,
            measured,
        } => {
            let (tw, th) = *measured;

            let text_x = match align {
                TextAlign::Left => x,
                TextAlign::Center => x + (w - tw) / 2.0,
                TextAlign::Right => x + w - tw,
            };

            let text_y = y + (h - th) / 2.0;

            font::draw_text_styled(
                pm,
                text,
                *size,
                *color,
                text_x,
                text_y,
                font,
                *weight,
                *italic,
                *letter_spacing,
            );
        }

        Node::Svg(s) => {
            let (sw, sh) = svg::size_for(&s.path, dim_alloc(s.width, w), dim_alloc(s.height, h));

            draw_svg_at(pm, &s.path, sw, sh, s.color, x, y);
        }

        Node::Image(image) => {
            draw_image(image, pm, x, y, w, h);
        }

        Node::Button(b) => {
            draw_button(b, pm, x, y, w, h, ctx);
        }

        Node::Container(c) => {
            draw_container(c, pm, x, y, w, h, ctx);
        }

        Node::Grid(grid) => {
            draw_grid(grid, pm, x, y, w, h, ctx);
        }

        Node::ScrollView(scroll) => {
            draw_scroll_view(scroll, pm, x, y, w, h, ctx);
        }

        Node::TextField(field) => {
            draw_text_field(field, pm, x, y, w, h, ctx);
        }
    }
}

// ---------- Tooltip con flecha inferior ----------

#[allow(clippy::too_many_arguments)]
pub fn draw_tooltip_callout(
    pm: &mut Pixmap,
    text: &str,
    anchor_x: f32,
    anchor_y: f32,
    size: f32,
    font_family: &str,
    padding_x: f32,
    padding_y: f32,
    radius: f32,
    arrow_w: f32,
    arrow_h: f32,
    bg: [u8; 4],
    fg: [u8; 4],
) {
    if text.is_empty() {
        return;
    }

    let (tw, th) = font::measure_styled(text, size, font_family, 500, false, 0.0);
    let box_w = (tw + padding_x * 2.0).max(arrow_w + radius * 2.0);
    let box_h = (th + padding_y * 2.0).max(size + padding_y * 2.0);
    let total_h = box_h + arrow_h;

    let max_w = pm.width() as f32;
    let margin = 4.0_f32.min(max_w * 0.1);

    let box_x = (anchor_x - box_w * 0.5)
        .max(margin)
        .min((max_w - margin - box_w).max(margin));
    let box_y = (anchor_y - total_h).max(0.0);

    let r = radius.min(box_w * 0.5).min(box_h * 0.5).max(0.0);
    let k = 0.5523 * r;

    let tip_x = anchor_x.clamp(box_x + r + arrow_w * 0.5, box_x + box_w - r - arrow_w * 0.5);
    let half_arrow = arrow_w * 0.5;
    let base_y = box_y + box_h;
    let tip_y = base_y + arrow_h;

    let mut pb = PathBuilder::new();
    pb.move_to(box_x + r, box_y);
    pb.line_to(box_x + box_w - r, box_y);
    pb.cubic_to(
        box_x + box_w - r + k,
        box_y,
        box_x + box_w,
        box_y + r - k,
        box_x + box_w,
        box_y + r,
    );
    pb.line_to(box_x + box_w, base_y - r);
    pb.cubic_to(
        box_x + box_w,
        base_y - r + k,
        box_x + box_w - r + k,
        base_y,
        box_x + box_w - r,
        base_y,
    );

    pb.line_to((tip_x + half_arrow).min(box_x + box_w - r), base_y);
    pb.line_to(tip_x, tip_y);
    pb.line_to((tip_x - half_arrow).max(box_x + r), base_y);

    pb.line_to(box_x + r, base_y);
    pb.cubic_to(
        box_x + r - k,
        base_y,
        box_x,
        base_y - r + k,
        box_x,
        base_y - r,
    );
    pb.line_to(box_x, box_y + r);
    pb.cubic_to(box_x, box_y + r - k, box_x + r - k, box_y, box_x + r, box_y);
    pb.close();

    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(bg[0], bg[1], bg[2], bg[3]);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    let text_x = box_x + (box_w - tw) * 0.5;
    let text_y = box_y + (box_h - th) * 0.5;
    font::draw_text_styled(
        pm,
        text,
        size,
        fg,
        text_x,
        text_y,
        font_family,
        500,
        false,
        0.0,
    );
}

// ---------- Posicionamiento absoluto ----------

fn draw_absolute_children(
    children: &[Node],
    pm: &mut Pixmap,
    container: (f32, f32, f32, f32),
    ctx: &mut DrawCtx,
) {
    let mut absolutes: Vec<&AbsoluteNode> = children
        .iter()
        .filter_map(|child| match child {
            Node::Absolute(absolute) => Some(absolute),
            _ => None,
        })
        .collect();

    if absolutes.is_empty() {
        return;
    }

    absolutes.sort_by_key(|absolute| absolute.z_index);

    for absolute in absolutes {
        draw_positioned(absolute, pm, container, ctx);
    }
}

fn draw_positioned(
    absolute: &AbsoluteNode,
    pm: &mut Pixmap,
    (cx, cy, cw, ch): (f32, f32, f32, f32),
    ctx: &mut DrawCtx,
) {
    let left = absolute.left.map(|offset| offset.resolve(cw));
    let right = absolute.right.map(|offset| offset.resolve(cw));
    let top = absolute.top.map(|offset| offset.resolve(ch));
    let bottom = absolute.bottom.map(|offset| offset.resolve(ch));

    let (dim_w, dim_h) = absolute.node.dims();

    let (natural_w, natural_h) = measure_in(&absolute.node, Some(cw), Some(ch));

    let w = match (dim_w, left, right) {
        (Dim::Auto, Some(l), Some(r)) => (cw - l - r).max(0.0),
        _ => natural_w,
    };

    let h = match (dim_h, top, bottom) {
        (Dim::Auto, Some(t), Some(b)) => (ch - t - b).max(0.0),
        _ => natural_h,
    };

    let x = match (left, right) {
        (Some(l), _) => cx + l,
        (None, Some(r)) => cx + cw - r - w,
        (None, None) => cx,
    };

    let y = match (top, bottom) {
        (Some(t), _) => cy + t,
        (None, Some(b)) => cy + ch - b - h,
        (None, None) => cy,
    };

    draw(&absolute.node, pm, x, y, w, h, ctx);
}

// ---------- Imágenes ----------

fn draw_image(image: &ImageNode, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    let source_w = image.pixmap.width() as f32;
    let source_h = image.pixmap.height() as f32;

    if source_w <= 0.0 || source_h <= 0.0 {
        return;
    }

    let (scale_x, scale_y) = match image.fit {
        ImageFit::Stretch => (w / source_w, h / source_h),

        ImageFit::Cover => {
            let scale = (w / source_w).max(h / source_h);
            (scale, scale)
        }

        ImageFit::Contain => {
            let scale = (w / source_w).min(h / source_h);
            (scale, scale)
        }
    };

    let rendered_w = source_w * scale_x;
    let rendered_h = source_h * scale_y;

    let offset_x = x + (w - rendered_w) / 2.0;
    let offset_y = y + (h - rendered_h) / 2.0;

    let (dx, dy, dw, dh) = match image.fit {
        ImageFit::Contain => (offset_x, offset_y, rendered_w, rendered_h),
        _ => (x, y, w, h),
    };

    let Some(rect) = Rect::from_xywh(dx, dy, dw, dh) else {
        return;
    };

    let mut paint = Paint::default();

    paint.shader = Pattern::new(
        image.pixmap.as_ref().as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bilinear,
        1.0,
        Transform::from_row(scale_x, 0.0, 0.0, scale_y, offset_x, offset_y),
    );

    pm.fill_rect(rect, &paint, Transform::identity(), None);
}

fn draw_svg_at(
    pm: &mut Pixmap,
    path: &Path,
    w: f32,
    h: f32,
    tint: Option<[u8; 4]>,
    x: f32,
    y: f32,
) {
    let pw = w.round().max(1.0) as u32;
    let ph = h.round().max(1.0) as u32;

    if let Some(r) = svg::raster(path, pw, ph) {
        svg::blit(pm, &r, x.round() as i32, y.round() as i32, tint);
    }
}

// ---------- Botones ----------

fn draw_button(b: &Button, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, ctx: &mut DrawCtx) {
    let id = ctx.hits.len();
    let l = button_layout(b);

    let natural_w = l.content_w + 2.0 * b.padding;
    let natural_h = l.content_h + 2.0 * b.padding;

    let bw = match b.width {
        Dim::Auto => natural_w,
        Dim::Px(v) => v,
        _ => w,
    };

    let bh = match b.height {
        Dim::Auto => natural_h,
        Dim::Px(v) => v,
        _ => h,
    };

    ctx.hits.push(Hit {
        x,
        y,
        w: bw,
        h: bh,
        command: b.command.clone(),
        on_click: b.on_click.clone(),
        on_right_click: b.on_right_click.clone(),
        drag_index: b.drag_index,
    });

    let is_being_dragged = ctx.dragging_hit == Some(id);
    let draw_x = if is_being_dragged {
        ctx.drag_pointer_x.map(|px| px - bw / 2.0).unwrap_or(x)
    } else {
        x
    };

    let bg = if is_being_dragged || ctx.pressed == Some(id) {
        b.pressed_color
    } else if ctx.hover == Some(id) {
        b.hover_color
    } else {
        b.color
    };

    fill_rounded_rect(pm, draw_x, y, bw, bh, b.radius, bg);

    if ctx.hover == Some(id) && !is_being_dragged && ctx.dragging_hit.is_none() {
        if let Some(label) = &b.tooltip {
            if !label.is_empty() {
                ctx.pending_tooltip = Some(PendingTooltip {
                    text: label.clone(),
                    anchor_x: draw_x + bw * 0.5,
                    anchor_y: y - 8.0,
                    size: 13.0,
                    font: b.font.clone(),
                    padding_x: 12.0,
                    padding_y: 8.0,
                    radius: 8.0,
                    arrow_width: 10.0,
                    arrow_height: 6.0,
                    background: [24, 24, 28, 242],
                    text_color: [245, 248, 250, 255],
                });
            }
        }
    }

    if is_being_dragged {
        stroke_rounded_rect(
            pm,
            draw_x,
            y,
            bw,
            bh,
            b.radius,
            [255, 255, 255, 190],
            1.5,
        );
    }

    if !b.children.is_empty() {
        let content_x = draw_x + b.padding;
        let content_y = y + b.padding;

        let content_w = (bw - b.padding * 2.0).max(0.0);
        let content_h = (bh - b.padding * 2.0).max(0.0);

        let mut child_y = content_y;

        for child in &b.children {
            if child.is_absolute() {
                continue;
            }

            let (_, natural_h) = measure_in(child, Some(content_w), None);

            let child_h = match child.dims().1 {
                Dim::Fill => content_h,
                Dim::Px(value) => value,
                _ => natural_h,
            };

            draw(child, pm, content_x, child_y, content_w, child_h, ctx);

            child_y += child_h;
        }

        draw_absolute_children(&b.children, pm, (draw_x, y, bw, bh), ctx);
    } else {
        let content_x = match b.text_align {
            TextAlign::Left => draw_x + b.padding,
            TextAlign::Center => draw_x + (bw - l.content_w) / 2.0,
            TextAlign::Right => draw_x + bw - b.padding - l.content_w,
        };

        let mut cx = content_x;

        if let (Some(path), Some((iw, ih))) = (&b.icon, l.icon) {
            draw_svg_at(
                pm,
                path,
                iw,
                ih,
                Some(b.text_color),
                cx,
                y + (bh - ih) / 2.0,
            );

            cx += iw;

            if !b.text.is_empty() {
                cx += ICON_GAP;
            }
        }

        if !b.text.is_empty() {
            font::draw_text_styled(
                pm,
                &b.text,
                b.size,
                b.text_color,
                cx,
                y + (bh - l.text.1) / 2.0,
                &b.font,
                400,
                false,
                0.0,
            );
        }
    }
}

// ---------- TextField ----------

fn draw_text_field(
    field: &TextField,
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    ctx: &mut DrawCtx,
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    fill_rounded_rect(pm, x, y, w, h, field.radius, field.background);

    let focused = ctx.focused_text.as_deref() == Some(field.id.as_str());

    if focused {
        stroke_rounded_rect(pm, x, y, w, h, field.radius, field.border_color, 1.5);
    }

    let is_placeholder = field.value.is_empty();
    let text = if is_placeholder {
        &field.placeholder
    } else {
        &field.value
    };

    let color = if is_placeholder {
        field.placeholder_color
    } else {
        field.text_color
    };

    let text_x = x + field.padding;
    let measured = font::measure(text, field.size);
    let text_y = y + (h - measured.1) / 2.0;

    font::draw_text(pm, text, field.size, color, text_x, text_y);

    if focused {
        let cursor_x = if field.value.is_empty() {
            text_x
        } else {
            text_x + measured.0
        };

        fill_rounded_rect(
            pm,
            cursor_x + 1.0,
            y + (h - field.size) / 2.0,
            1.5,
            field.size,
            0.5,
            field.cursor_color,
        );
    }

    ctx.text_fields.push(TextFieldHit {
        id: field.id.clone(),
        x,
        y,
        w,
        h,
    });
}

// ---------- Contenedores ----------

fn draw_container(
    c: &Container,
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    ctx: &mut DrawCtx,
) {
    let bx = x + c.margin.left;
    let by = y + c.margin.top;

    let bw = match c.width {
        Dim::Px(v) => v,
        _ => w - c.margin.horizontal(),
    }
    .max(0.0);

    let bh = match c.height {
        Dim::Px(v) => v,
        _ => h - c.margin.vertical(),
    }
    .max(0.0);

    if let Some(bg) = c.background {
        fill_rounded_rect(pm, bx, by, bw, bh, c.radius, bg);
    }

    let ix = bx + c.padding.left;
    let iy = by + c.padding.top;

    let iw = (bw - c.padding.horizontal()).max(0.0);
    let ih = (bh - c.padding.vertical()).max(0.0);

    if c.clip {
        draw_clipped(c, pm, (bx, by, bw, bh), (ix, iy, iw, ih), ctx);
    } else {
        draw_children(c, pm, (ix, iy, iw, ih), (bx, by, bw, bh), ctx);
    }
}

fn draw_children(
    c: &Container,
    pm: &mut Pixmap,
    (ix, iy, iw, ih): (f32, f32, f32, f32),
    outer: (f32, f32, f32, f32),
    ctx: &mut DrawCtx,
) {
    match c.kind {
        Kind::Row => {
            layout_linear(c, pm, ix, iy, iw, ih, true, ctx);
        }

        Kind::Column => {
            layout_linear(c, pm, ix, iy, iw, ih, false, ctx);
        }

        Kind::Stack => {
            for child in c.children.iter().filter(|child| !child.is_absolute()) {
                if matches!(child, Node::Spacer { .. }) {
                    continue;
                }

                let (cw, ch) = measure_in(child, Some(iw), Some(ih));

                let ox = match c.justify {
                    Justify::Center => (iw - cw) / 2.0,
                    Justify::End => iw - cw,
                    _ => 0.0,
                };

                let oy = match c.align {
                    Align::Center => (ih - ch) / 2.0,
                    Align::End => ih - ch,
                    _ => 0.0,
                };

                let dh = if c.align == Align::Stretch { ih } else { ch };

                draw(child, pm, ix + ox, iy + oy, cw, dh, ctx);
            }
        }
    }

    draw_absolute_children(&c.children, pm, outer, ctx);
}

// ---------- Grid ----------

fn draw_grid(grid: &Grid, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, ctx: &mut DrawCtx) {
    let gx = x + grid.margin.left;
    let gy = y + grid.margin.top;

    let gw = match grid.width {
        Dim::Px(v) => v,
        _ => w - grid.margin.horizontal(),
    }
    .max(0.0);

    let gh = match grid.height {
        Dim::Px(v) => v,
        _ => h - grid.margin.vertical(),
    }
    .max(0.0);

    let ix = gx + grid.padding.left;
    let iy = gy + grid.padding.top;

    let iw = (gw - grid.padding.horizontal()).max(0.0);
    let ih = (gh - grid.padding.vertical()).max(0.0);

    let flow: Vec<&Node> = grid
        .children
        .iter()
        .filter(|child| !child.is_absolute())
        .collect();

    if !flow.is_empty() {
        let columns = grid.columns.max(1);
        let (natural_cell_w, natural_cell_h) = grid_cell_size(grid);

        let cell_w = grid.cell_width.unwrap_or_else(|| {
            let gaps = grid.column_gap * columns.saturating_sub(1) as f32;
            ((iw - gaps) / columns as f32).max(natural_cell_w)
        });

        let cell_h = natural_cell_h;

        for (index, child) in flow.iter().copied().enumerate() {
            let column = index % columns;
            let row = index / columns;

            let cell_x = ix + column as f32 * (cell_w + grid.column_gap);
            let cell_y = iy + row as f32 * (cell_h + grid.row_gap);

            if cell_y >= iy + ih {
                break;
            }

            let (cw, ch) = measure_in(child, Some(cell_w), Some(cell_h));

            let child_w = if child.dims().0 == Dim::Fill {
                cell_w
            } else {
                cw.min(cell_w)
            };

            let child_h = if child.dims().1 == Dim::Fill {
                cell_h
            } else {
                ch.min(cell_h)
            };

            let child_x = cell_x + (cell_w - child_w) / 2.0;
            let child_y = cell_y + (cell_h - child_h) / 2.0;

            draw(child, pm, child_x, child_y, child_w, child_h, ctx);
        }
    }

    draw_absolute_children(&grid.children, pm, (gx, gy, gw, gh), ctx);
}

// ---------- ScrollView ----------

fn draw_scroll_view(
    scroll: &ScrollView,
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    ctx: &mut DrawCtx,
) {
    let sw = match scroll.width {
        Dim::Px(v) => v,
        _ => w,
    }
    .max(0.0);

    let sh = match scroll.height {
        Dim::Px(v) => v,
        _ => h,
    }
    .max(0.0);

    if sw <= 0.0 || sh <= 0.0 {
        return;
    }

    if let Some(bg) = scroll.background {
        fill_rounded_rect(pm, x, y, sw, sh, scroll.radius, bg);
    }

    let ix = x + scroll.padding.left;
    let iy = y + scroll.padding.top;
    let iw = (sw - scroll.padding.horizontal()).max(0.0);
    let ih = (sh - scroll.padding.vertical()).max(0.0);

    let (_, content_h) = measure_in(&scroll.child, Some(iw), None);

    let max_scroll = (content_h - ih).max(0.0);
    let scroll_y = scroll.scroll_y.clamp(0.0, max_scroll);

    ctx.scroll_areas.push(ScrollHit {
        id: scroll.id.clone(),
        x,
        y,
        w: sw,
        h: sh,
        content_height: content_h,
        scroll_y,
    });

    draw_scroll_clipped(
        &scroll.child,
        pm,
        (x, y, sw, sh),
        (ix, iy, iw, ih),
        scroll_y,
        ctx,
    );
}

fn draw_scroll_clipped(
    child: &Node,
    pm: &mut Pixmap,
    (vx, vy, vw, vh): (f32, f32, f32, f32),
    (ix, iy, iw, _ih): (f32, f32, f32, f32),
    scroll_y: f32,
    ctx: &mut DrawCtx,
) {
    let ox = vx.floor();
    let oy = vy.floor();

    let lw = ((vx + vw) - ox).ceil().max(1.0) as u32;
    let lh = ((vy + vh) - oy).ceil().max(1.0) as u32;

    let Some(mut layer) = Pixmap::new(lw, lh) else {
        return;
    };

    let start_hits = ctx.hits.len();
    let start_fields = ctx.text_fields.len();

    draw(
        child,
        &mut layer,
        ix - ox,
        iy - oy - scroll_y,
        iw,
        measure_in(child, Some(iw), None).1,
        ctx,
    );

    for hit in &mut ctx.hits[start_hits..] {
        hit.x += ox;
        hit.y += oy;

        let x0 = hit.x.max(vx);
        let y0 = hit.y.max(vy);
        let x1 = (hit.x + hit.w).min(vx + vw);
        let y1 = (hit.y + hit.h).min(vy + vh);

        hit.x = x0;
        hit.y = y0;
        hit.w = (x1 - x0).max(0.0);
        hit.h = (y1 - y0).max(0.0);
    }

    for field in &mut ctx.text_fields[start_fields..] {
        field.x += ox;
        field.y += oy;

        let x0 = field.x.max(vx);
        let y0 = field.y.max(vy);
        let x1 = (field.x + field.w).min(vx + vw);
        let y1 = (field.y + field.h).min(vy + vh);

        field.x = x0;
        field.y = y0;
        field.w = (x1 - x0).max(0.0);
        field.h = (y1 - y0).max(0.0);
    }

    composite_clipped(pm, &layer, (ox, oy, lw, lh), (vx, vy, vw, vh), 0.0);
}

// ---------- Clipping de Container ----------

fn draw_clipped(
    c: &Container,
    pm: &mut Pixmap,
    (bx, by, bw, bh): (f32, f32, f32, f32),
    (ix, iy, iw, ih): (f32, f32, f32, f32),
    ctx: &mut DrawCtx,
) {
    let ox = bx.floor();
    let oy = by.floor();

    let lw = ((bx + bw) - ox).ceil().max(1.0) as u32;
    let lh = ((by + bh) - oy).ceil().max(1.0) as u32;

    let Some(mut layer) = Pixmap::new(lw, lh) else {
        return;
    };

    let start_hits = ctx.hits.len();
    let start_fields = ctx.text_fields.len();

    draw_children(
        c,
        &mut layer,
        (ix - ox, iy - oy, iw, ih),
        (bx - ox, by - oy, bw, bh),
        ctx,
    );

    for hit in &mut ctx.hits[start_hits..] {
        hit.x += ox;
        hit.y += oy;

        let x0 = hit.x.max(bx);
        let y0 = hit.y.max(by);
        let x1 = (hit.x + hit.w).min(bx + bw);
        let y1 = (hit.y + hit.h).min(by + bh);

        hit.x = x0;
        hit.y = y0;
        hit.w = (x1 - x0).max(0.0);
        hit.h = (y1 - y0).max(0.0);
    }

    for field in &mut ctx.text_fields[start_fields..] {
        field.x += ox;
        field.y += oy;

        let x0 = field.x.max(bx);
        let y0 = field.y.max(by);
        let x1 = (field.x + field.w).min(bx + bw);
        let y1 = (field.y + field.h).min(by + bh);

        field.x = x0;
        field.y = y0;
        field.w = (x1 - x0).max(0.0);
        field.h = (y1 - y0).max(0.0);
    }

    composite_clipped(pm, &layer, (ox, oy, lw, lh), (bx, by, bw, bh), c.radius);
}

fn composite_clipped(
    pm: &mut Pixmap,
    layer: &Pixmap,
    (ox, oy, lw, lh): (f32, f32, u32, u32),
    (bx, by, bw, bh): (f32, f32, f32, f32),
    radius: f32,
) {
    let aligned = bx == ox && by == oy && bw.fract() == 0.0 && bh.fract() == 0.0;

    let mask = if radius > 0.0 || !aligned {
        Pixmap::new(lw, lh).map(|mut mask| {
            fill_rounded_rect(
                &mut mask,
                bx - ox,
                by - oy,
                bw,
                bh,
                radius,
                [255, 255, 255, 255],
            );
            mask
        })
    } else {
        None
    };

    let pw = pm.width() as i32;
    let ph = pm.height() as i32;

    let src = layer.data();
    let msk = mask.as_ref().map(|mask| mask.data());
    let dst = pm.data_mut();

    for ly in 0..lh as i32 {
        let py = oy as i32 + ly;

        if py < 0 || py >= ph {
            continue;
        }

        for lx in 0..lw as i32 {
            let px = ox as i32 + lx;

            if px < 0 || px >= pw {
                continue;
            }

            let si = ((ly as u32 * lw + lx as u32) * 4) as usize;

            let cov = msk.map_or(255, |m| m[si + 3] as u32);
            let sa = src[si + 3] as u32;

            if cov == 0 || sa == 0 {
                continue;
            }

            let a = sa * cov / 255;
            let inv = 255 - a;
            let di = ((py * pw + px) * 4) as usize;

            for k in 0..3 {
                let s = src[si + k] as u32 * cov / 255;

                dst[di + k] = (s + dst[di + k] as u32 * inv / 255) as u8;
            }

            dst[di + 3] = (a + dst[di + 3] as u32 * inv / 255) as u8;
        }
    }
}

// ---------- Layout lineal ----------

#[allow(clippy::too_many_arguments)]
fn layout_linear(
    c: &Container,
    pm: &mut Pixmap,
    ix: f32,
    iy: f32,
    iw: f32,
    ih: f32,
    horizontal: bool,
    ctx: &mut DrawCtx,
) {
    let flow: Vec<&Node> = c
        .children
        .iter()
        .filter(|child| !child.is_absolute())
        .collect();

    let n = flow.len();

    if n == 0 {
        return;
    }

    let (main_avail, cross_avail) = if horizontal { (iw, ih) } else { (ih, iw) };

    let mut slots: Vec<(Option<f32>, f32)> = Vec::with_capacity(n);

    for child in flow.iter().copied() {
        let slot = match child {
            Node::Spacer { size: Some(size) } => (Some(*size), 0.0),
            Node::Spacer { size: None } => (None, 0.0),

            other => {
                let (dw, dh) = other.dims();
                let main_dim = if horizontal { dw } else { dh };

                let (tw, th) = measure_in(other, Some(iw), Some(ih));

                let (main, cross) = if horizontal { (tw, th) } else { (th, tw) };

                if main_dim == Dim::Fill {
                    (None, cross)
                } else {
                    (Some(main), cross)
                }
            }
        };

        slots.push(slot);
    }

    let flex_count = slots.iter().filter(|slot| slot.0.is_none()).count();

    let fixed_total: f32 =
        slots.iter().filter_map(|slot| slot.0).sum::<f32>() + c.gap * (n - 1) as f32;

    let free = (main_avail - fixed_total).max(0.0);

    let (mut pos, extra_gap) = if flex_count > 0 {
        (0.0, 0.0)
    } else {
        match c.justify {
            Justify::Start => (0.0, 0.0),
            Justify::Center => (free / 2.0, 0.0),
            Justify::End => (free, 0.0),
            Justify::SpaceBetween => (0.0, if n > 1 { free / (n - 1) as f32 } else { 0.0 }),
        }
    };

    let flex_size = if flex_count > 0 {
        free / flex_count as f32
    } else {
        0.0
    };

    let next_hit_start = ctx.hits.len();

    struct LinearItem<'a> {
        child: &'a Node,
        hit_idx: usize,
        cx: f32,
        cy: f32,
        cw: f32,
        ch: f32,
        drag_idx: Option<usize>,
    }

    let mut items: Vec<LinearItem<'_>> = Vec::with_capacity(n);
    let mut running_hit_idx = next_hit_start;

    for (child, (main_opt, cross)) in flow.iter().copied().zip(&slots) {
        let main = main_opt.unwrap_or(flex_size);

        let (cross_size, cross_off) = match c.align {
            Align::Stretch => (cross_avail, 0.0),
            Align::Start => (*cross, 0.0),
            Align::Center => (*cross, (cross_avail - *cross) / 2.0),
            Align::End => (*cross, cross_avail - *cross),
        };

        let (cx, cy, cw, ch) = if horizontal {
            (ix + pos, iy + cross_off, main, cross_size)
        } else {
            (ix + cross_off, iy + pos, cross_size, main)
        };

        let drag_idx = match child {
            Node::Button(b) => b.drag_index,
            _ => None,
        };

        let hit_idx = running_hit_idx;
        if matches!(child, Node::Button(_)) {
            running_hit_idx += 1;
        }

        items.push(LinearItem {
            child,
            hit_idx,
            cx,
            cy,
            cw,
            ch,
            drag_idx,
        });

        pos += main + c.gap + extra_gap;
    }

    let mut indicator_x: Option<f32> = None;

    if horizontal {
        if let (Some(drag_hit_idx), Some(raw_target_slot)) =
            (ctx.dragging_hit, ctx.drag_target_slot)
        {
            let draggable_positions: Vec<usize> = items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| item.drag_idx.map(|_| i))
                .collect();

            if !draggable_positions.is_empty() {
                let target_slot = raw_target_slot.min(draggable_positions.len() - 1);

                if let Some(dragged_item_pos) = draggable_positions
                    .iter()
                    .position(|&i| items[i].hit_idx == drag_hit_idx)
                {
                    let target_item = &items[draggable_positions[target_slot]];
                    indicator_x = if target_slot >= dragged_item_pos {
                        Some(target_item.cx + target_item.cw + c.gap * 0.5)
                    } else {
                        Some(target_item.cx - c.gap * 0.5)
                    };
                }
            }
        }
    }

    let mut dragged_item: Option<LinearItem<'_>> = None;

    for item in items {
        let is_dragged_button = horizontal
            && item.drag_idx.is_some()
            && ctx.dragging_hit == Some(item.hit_idx);

        if is_dragged_button {
            dragged_item = Some(item);
            continue;
        }

        draw(item.child, pm, item.cx, item.cy, item.cw, item.ch, ctx);
    }

    if let Some(ind_x) = indicator_x {
        fill_rounded_rect(
            pm,
            ind_x - 1.5,
            iy + 4.0,
            3.0,
            (ih - 8.0).max(4.0),
            1.5,
            [255, 255, 255, 210],
        );
    }

    if let Some(item) = dragged_item {
        let drag_x = ctx
            .drag_pointer_x
            .map(|px| px - item.cw / 2.0)
            .unwrap_or(item.cx);
        draw(item.child, pm, drag_x, item.cy, item.cw, item.ch, ctx);
    }
}

// ---------- Formas ----------

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> SkPath {
    let k = 0.5523 * r;

    let mut pb = PathBuilder::new();

    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);

    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);

    pb.line_to(x + w, y + h - r);

    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);

    pb.line_to(x + r, y + h);

    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);

    pb.line_to(x, y + r);

    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);

    pb.close();
    pb.finish().unwrap()
}

fn fill_rounded_rect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, radius: f32, c: [u8; 4]) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);

    let path = if r > 0.0 {
        rounded_rect(x, y, w, h, r)
    } else {
        match Rect::from_xywh(x, y, w, h) {
            Some(rect) => PathBuilder::from_rect(rect),
            None => return,
        }
    };

    let mut paint = Paint::default();

    paint.set_color_rgba8(c[0], c[1], c[2], c[3]);
    paint.anti_alias = true;

    pm.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect(
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    color: [u8; 4],
    thickness: f32,
) {
    if w <= 0.0 || h <= 0.0 || thickness <= 0.0 {
        return;
    }

    let t = thickness.min(w / 2.0).min(h / 2.0);

    fill_rounded_rect(pm, x, y, w, t, radius, color);

    fill_rounded_rect(pm, x, y + h - t, w, t, radius, color);

    fill_rounded_rect(pm, x, y + t, t, (h - t * 2.0).max(0.0), 0.0, color);

    fill_rounded_rect(pm, x + w - t, y + t, t, (h - t * 2.0).max(0.0), 0.0, color);
}
