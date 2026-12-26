//! Colors and the few widgets egui does not have.
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Frame, Painter, Rect, Response, RichText, Stroke,
    StrokeKind, Style, Theme, Ui, Visuals, WidgetInfo, WidgetType, vec2,
};

/// Name, color on dark, color on light.
pub const ACCENTS: [(&str, Color32, Color32); 5] = [
    (
        "Ember",
        Color32::from_rgb(255, 148, 92),
        Color32::from_rgb(178, 74, 22),
    ),
    (
        "Moss",
        Color32::from_rgb(158, 206, 112),
        Color32::from_rgb(70, 112, 28),
    ),
    (
        "Lagoon",
        Color32::from_rgb(92, 206, 200),
        Color32::from_rgb(10, 112, 112),
    ),
    (
        "Rose",
        Color32::from_rgb(246, 142, 168),
        Color32::from_rgb(174, 42, 84),
    ),
    (
        "Honey",
        Color32::from_rgb(240, 200, 96),
        Color32::from_rgb(134, 94, 0),
    ),
];

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub fn apply(ctx: &egui::Context, light: bool, accent: usize) {
    let (theme, visuals) = if light {
        (Theme::Light, Visuals::light())
    } else {
        (Theme::Dark, Visuals::dark())
    };
    let [back, card, raised, hover, press, text, dim] = if light {
        [
            0xe9e2db, 0xfaf6f1, 0xece5de, 0xe0d7ce, 0xd3c8bd, 0x2c2422, 0x6c5f5a,
        ]
    } else {
        [
            0x141113, 0x1f1b1e, 0x2d272b, 0x3e353a, 0x4c4046, 0xeee6e2, 0xa49798,
        ]
    }
    .map(rgb);
    let (_, on_dark, on_light) = ACCENTS.get(accent).copied().unwrap_or(ACCENTS[0]);
    let accent = if light { on_light } else { on_dark };

    let mut s = Style {
        visuals,
        ..Default::default()
    };
    s.spacing.item_spacing = vec2(8.0, 8.0);
    s.spacing.button_padding = vec2(12.0, 7.0);
    s.spacing.slider_width = 180.0;
    s.spacing.menu_margin = egui::Margin::same(12);
    for font in s.text_styles.values_mut() {
        font.size *= 1.12;
    }
    let v = &mut s.visuals;
    v.panel_fill = back;
    v.window_fill = card;
    v.window_stroke = Stroke::new(1.0, raised);
    v.window_corner_radius = CornerRadius::same(16);
    v.menu_corner_radius = CornerRadius::same(12);
    v.extreme_bg_color = raised;
    v.weak_text_color = Some(dim);
    v.hyperlink_color = accent;
    v.selection.bg_fill = accent.gamma_multiply(0.25);
    v.selection.stroke = Stroke::new(1.0, accent);
    v.slider_trailing_fill = true;
    v.warn_fg_color = if light { rgb(0x1d7a4c) } else { rgb(0x7ed6a5) };
    v.error_fg_color = if light { rgb(0xb3261e) } else { rgb(0xff7a7a) };
    let w = &mut v.widgets;
    for (state, fill) in [
        (&mut w.noninteractive, card),
        (&mut w.inactive, raised),
        (&mut w.hovered, hover),
        (&mut w.active, press),
        (&mut w.open, hover),
    ] {
        state.weak_bg_fill = fill;
        state.bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke.color = text;
        state.corner_radius = CornerRadius::same(10);
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0, raised);
    ctx.set_theme(theme);
    ctx.set_style_of(theme, s);
}

pub fn dim(ui: &Ui) -> Color32 {
    ui.visuals().weak_text_color()
}
pub fn accent(ui: &Ui) -> Color32 {
    ui.visuals().hyperlink_color
}
/// "Connected" and "speaking".
pub fn live(ui: &Ui) -> Color32 {
    ui.visuals().warn_fg_color
}
pub fn alert(ui: &Ui) -> Color32 {
    ui.visuals().error_fg_color
}

pub fn card(ui: &Ui, margin: i8) -> Frame {
    Frame::new()
        .fill(ui.visuals().window_fill)
        .corner_radius(16)
        .inner_margin(margin)
}

pub fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().strong().color(dim(ui)));
}

/// The one important action in view.
pub fn primary(ui: &Ui, text: &str) -> egui::Button<'static> {
    let on_accent = if ui.visuals().dark_mode {
        rgb(0x141113)
    } else {
        Color32::WHITE
    };
    egui::Button::new(RichText::new(text).strong().color(on_accent)).fill(accent(ui))
}

/// A picture button. `label` is its tooltip and its name for screen readers.
pub fn icon(ui: &mut Ui, glyph: &str, label: &str, color: Option<Color32>, size: f32) -> Response {
    let color = color.unwrap_or(ui.visuals().text_color());
    let text = RichText::new(glyph).size(size * 0.6).color(color);
    ui.spacing_mut().button_padding = vec2(0.0, 0.0);
    let response = ui.add(
        egui::Button::new(text)
            .min_size(vec2(size, size))
            .corner_radius(size * 0.34),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    response.on_hover_text(label)
}

pub fn paint_avatar(painter: &Painter, rect: Rect, name: &str, ring: Option<Color32>) {
    const COLORS: [u32; 6] = [0xe8a87c, 0x94c4b6, 0xd691a3, 0xa9b0de, 0xd9c477, 0xb0cd86];
    let color = COLORS[name.bytes().map(usize::from).sum::<usize>() % COLORS.len()];
    let size = rect.width();
    painter.rect_filled(rect, size * 0.34, rgb(color));
    if let Some(ring) = ring {
        let width = (size * 0.06).max(2.0);
        painter.rect_stroke(
            rect.expand(width * 1.3),
            size * 0.4,
            Stroke::new(width, ring),
            StrokeKind::Middle,
        );
    }
    let initial = name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial,
        FontId::proportional(size * 0.52),
        rgb(0x141113),
    );
}

pub fn avatar(ui: &mut Ui, name: &str, size: f32, ring: Option<Color32>) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    paint_avatar(ui.painter(), rect, name, ring);
}
