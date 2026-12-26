//! Colors and the few widgets egui does not have.
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Frame, Id, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, Style, TextureHandle, Theme, Ui, Visuals, WidgetInfo, WidgetType, vec2,
};
use serde::{Deserialize, Serialize};

/// Name, light or not, and the colors: back, card, raised, hovered, pressed, text, dimmed text.
pub const THEMES: [(&str, bool, [u32; 7]); 5] = [
    (
        "Ash",
        false,
        [
            0x141113, 0x1f1b1e, 0x2d272b, 0x3e353a, 0x4c4046, 0xeee6e2, 0xa49798,
        ],
    ),
    (
        "Midnight",
        false,
        [
            0x000000, 0x0c0b0d, 0x1b191d, 0x2b282e, 0x3a363e, 0xe9e6ea, 0x99939d,
        ],
    ),
    (
        "Slate",
        false,
        [
            0x14181c, 0x1c2227, 0x293138, 0x38434c, 0x475560, 0xe4ebef, 0x94a3ad,
        ],
    ),
    (
        "Pine",
        false,
        [
            0x101613, 0x18211c, 0x24302a, 0x32433a, 0x41564b, 0xe3ece6, 0x92a59a,
        ],
    ),
    (
        "Paper",
        true,
        [
            0xe9e2db, 0xfaf6f1, 0xece5de, 0xe0d7ce, 0xd3c8bd, 0x2c2422, 0x6c5f5a,
        ],
    ),
];

pub const ACCENTS: [(&str, [u8; 3]); 6] = [
    ("Ember", [255, 148, 92]),
    ("Moss", [158, 206, 112]),
    ("Lagoon", [92, 206, 200]),
    ("Violet", [188, 158, 250]),
    ("Rose", [246, 142, 168]),
    ("Honey", [240, 200, 96]),
];

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub theme: usize,
    pub accent: [u8; 3],
    pub zoom: f32,
    /// Corner radius of the largest shapes. The others follow.
    pub rounding: u8,
    /// Separate cards instead of columns that touch.
    pub floating: bool,
    /// Smaller pictures and gaps in conversations.
    pub compact: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            theme: 0,
            accent: ACCENTS[0].1,
            zoom: 1.0,
            rounding: 16,
            floating: false,
            compact: false,
        }
    }
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let light = |c: Color32| {
        let [r, g, b, _] = egui::Rgba::from(c).to_array();
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    };
    (light(a) / light(b)).max(light(b) / light(a))
}

/// Moves a freely chosen color towards the text color until it can be read on `back`.
fn readable(color: Color32, back: Color32, text: Color32) -> Color32 {
    let steps = (0..=10).map(|i| color.lerp_to_gamma(text, i as f32 / 10.0));
    steps
        .into_iter()
        .find(|c| contrast(*c, back) >= 4.5)
        .unwrap_or(text)
}

/// The settings in use, for the parts that egui's own style cannot express.
pub fn look(ui: &Ui) -> Look {
    ui.data(|d| d.get_temp(Id::NULL)).unwrap_or_default()
}

pub fn apply(ctx: &egui::Context, look: &Look) {
    let (_, light, colors) = THEMES[look.theme.min(THEMES.len() - 1)];
    let (theme, visuals) = if light {
        (Theme::Light, Visuals::light())
    } else {
        (Theme::Dark, Visuals::dark())
    };
    let [back, card, raised, hover, press, text, dim] = colors.map(rgb);
    let [r, g, b] = look.accent;
    let accent = readable(Color32::from_rgb(r, g, b), raised, text);
    ctx.data_mut(|d| d.insert_temp(Id::NULL, *look));
    ctx.set_zoom_factor(look.zoom);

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
    v.window_corner_radius = CornerRadius::same(look.rounding);
    v.menu_corner_radius = CornerRadius::same(look.rounding * 3 / 4);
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
        state.corner_radius = CornerRadius::same(look.rounding * 5 / 8);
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
        .corner_radius(ui.visuals().window_corner_radius)
        .inner_margin(margin)
}

pub fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().strong().color(dim(ui)));
}

/// A part of the window: a card of its own, or see-through when the columns touch.
pub fn panel(ui: &Ui, margin: i8) -> Frame {
    if look(ui).floating {
        card(ui, margin)
    } else {
        Frame::new().inner_margin(margin)
    }
}

/// Black or white, whichever is easier to read on this color.
fn on(color: Color32) -> Color32 {
    let dark = rgb(0x141113);
    if contrast(color, dark) > contrast(color, Color32::WHITE) {
        dark
    } else {
        Color32::WHITE
    }
}

/// Corners of pictures and round buttons: from square to a circle.
fn corner(ui: &Ui, size: f32) -> f32 {
    size * look(ui).rounding as f32 / 48.0
}

/// The one important action in view.
pub fn primary(ui: &Ui, text: &str) -> egui::Button<'static> {
    let on_accent = on(accent(ui));
    egui::Button::new(RichText::new(text).strong().color(on_accent)).fill(accent(ui))
}

/// A picture button. `label` is its tooltip and its name for screen readers.
pub fn icon(ui: &mut Ui, glyph: &str, label: &str, color: Option<Color32>, size: f32) -> Response {
    let color = color.unwrap_or(ui.visuals().text_color());
    let text = RichText::new(glyph).size(size * 0.6).color(color);
    ui.spacing_mut().button_padding = vec2(0.0, 0.0);
    let corner = corner(ui, size);
    let response = ui.add(
        egui::Button::new((egui::Atom::grow(), text, egui::Atom::grow()))
            .gap(0.0)
            .min_size(vec2(size, size))
            .corner_radius(corner),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    response.on_hover_text(label)
}

/// One entry in the list of servers.
pub fn server(ui: &mut Ui, title: &str, hint: &str, here: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(46.0, 46.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, here, hint));
    let active = here || response.hovered() || response.has_focus();
    let fill = if active {
        accent(ui)
    } else {
        ui.visuals().extreme_bg_color
    };
    ui.painter().rect_filled(rect, corner(ui, 46.0), fill);
    let words = title.split_whitespace().filter_map(|w| w.chars().next());
    let initials: String = words.take(2).flat_map(char::to_uppercase).collect();
    let color = if active {
        on(fill)
    } else {
        ui.visuals().text_color()
    };
    let font = FontId::proportional(18.0);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, initials, font, color);
    if here {
        let mark = Rect::from_center_size(rect.left_center() - vec2(10.0, 0.0), vec2(6.0, 28.0));
        ui.painter().rect_filled(mark, 3, ui.visuals().text_color());
    }
    response.on_hover_text(hint)
}

pub fn paint_avatar(
    ui: &Ui,
    rect: Rect,
    name: &str,
    picture: Option<TextureHandle>,
    ring: Option<Color32>,
) {
    const COLORS: [u32; 6] = [0xe8a87c, 0x94c4b6, 0xd691a3, 0xa9b0de, 0xd9c477, 0xb0cd86];
    let size = rect.width();
    let corner = corner(ui, size);
    let painter = ui.painter();
    if let Some(picture) = picture {
        egui::Image::new(&picture)
            .corner_radius(corner)
            .paint_at(ui, rect);
    } else {
        let color = COLORS[name.bytes().map(usize::from).sum::<usize>() % COLORS.len()];
        painter.rect_filled(rect, corner, rgb(color));
        let initial = name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string();
        let font = FontId::proportional(size * 0.52);
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            initial,
            font,
            rgb(0x141113),
        );
    }
    if let Some(ring) = ring {
        let width = (size * 0.06).max(2.0);
        let stroke = Stroke::new(width, ring);
        let around = rect.expand(width * 1.3);
        painter.rect_stroke(around, corner + width * 1.3, stroke, StrokeKind::Middle);
    }
}

pub fn avatar(
    ui: &mut Ui,
    name: &str,
    picture: Option<TextureHandle>,
    size: f32,
    ring: Option<Color32>,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_avatar(ui, rect, name, picture, ring);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_accent_is_readable_everywhere() {
        for (name, _, colors) in THEMES {
            let [_, card, raised, _, _, text, dim] = colors.map(rgb);
            assert!(
                contrast(text, card) > 7.0 && contrast(dim, card) > 4.5,
                "{name}"
            );
            for accent in [
                [0, 0, 0],
                [255, 255, 255],
                [90, 90, 90],
                [0, 0, 255],
                ACCENTS[0].1,
            ] {
                let [r, g, b] = accent;
                let accent = readable(Color32::from_rgb(r, g, b), raised, text);
                assert!(
                    contrast(accent, raised) >= 4.5 && contrast(on(accent), accent) >= 4.5,
                    "{name}"
                );
            }
        }
    }
}
