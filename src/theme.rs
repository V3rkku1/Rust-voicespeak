//! Colors and the few widgets egui does not have.
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Id,
    Rect, Response, RichText, Sense, Stroke, StrokeKind, Style, TextStyle, TextureHandle, Theme,
    Ui, Visuals, WidgetInfo, WidgetType, vec2,
};
use serde::{Deserialize, Serialize};
use voicespeak::Presence;

/// Name, light or not, and the colors: back, card, raised, hovered, pressed, text, dimmed text.
/// Settings remember the position, so new ones go to the end.
pub const THEMES: [(&str, bool, [u32; 7]); 6] = [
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
            0xe9e2db, 0xfaf6f1, 0xe0d6cc, 0xd5c9bd, 0xc8baad, 0x2c2422, 0x6c5f5a,
        ],
    ),
    (
        "Charcoal",
        false,
        [
            0x1e1f22, 0x2b2d31, 0x383a40, 0x404249, 0x4e5058, 0xdbdee1, 0x949ba4,
        ],
    ),
];

pub const ACCENTS: [(&str, [u8; 3]); 7] = [
    ("Blurple", [88, 101, 242]),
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
    /// Missing in files from before `refresh`.
    #[serde(default)]
    refreshed: bool,
}

impl Look {
    /// Moves those who never chose colors from the old defaults to the new ones, once.
    pub fn refresh(&mut self) {
        let refreshed = std::mem::replace(&mut self.refreshed, true);
        if !refreshed && (self.theme, self.accent) == (0, [255, 148, 92]) {
            let new = Self::default();
            (self.theme, self.accent) = (new.theme, new.accent);
        }
    }
}

impl Default for Look {
    fn default() -> Self {
        Self {
            theme: 5,
            accent: ACCENTS[0].1,
            zoom: 1.0,
            rounding: 16,
            floating: false,
            compact: false,
            refreshed: true,
        }
    }
}

pub const fn rgb(hex: u32) -> Color32 {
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

/// Text gets its weight from the font, because egui's `strong` only changes the color.
// Skipped: semibold and italic files, half a megabyte each.
pub fn fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut bold = fonts.families[&FontFamily::Proportional].clone();
    bold.insert(0, "bold".into());
    fonts.families.insert(FontFamily::Name("bold".into()), bold);
    let regular = fonts.families.get_mut(&FontFamily::Proportional).unwrap();
    regular.insert(0, "regular".into());
    let files: [(&str, &[u8]); 2] = [
        ("regular", include_bytes!("../fonts/NotoSans-Regular.ttf")),
        ("bold", include_bytes!("../fonts/NotoSans-Bold.ttf")),
    ];
    for (name, file) in files {
        let data = FontData::from_static(file);
        fonts.font_data.insert(name.into(), data.into());
    }
    ctx.set_fonts(fonts);
}

pub fn bold(text: impl Into<String>) -> RichText {
    let family = FontFamily::Name("bold".into());
    RichText::new(text).family(family).strong()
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
    for (style, font) in &mut s.text_styles {
        font.size = match style {
            TextStyle::Small => 12.0,
            TextStyle::Heading => 20.0,
            _ => 15.0,
        };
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
    v.warn_fg_color = if light { rgb(0x1d7a4c) } else { rgb(0x2dc770) };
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
        state.corner_radius = CornerRadius::same(look.rounding / 2);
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
/// The accent as it was chosen, for shapes. Text on it takes its color from `on`.
fn fill(ui: &Ui) -> Color32 {
    let [r, g, b] = look(ui).accent;
    Color32::from_rgb(r, g, b)
}
/// Behind white text: hanging up, counts of unread messages, shared screens.
pub const RED: Color32 = rgb(0xda373c);
/// Behind messages that mention the user.
pub const GOLD: Color32 = rgb(0xf0b232);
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
    ui.label(bold(text).small().color(dim(ui)));
}

/// A part of the window: a card of its own, or see-through when the columns touch.
pub fn panel(ui: &Ui, margin: i8) -> Frame {
    if look(ui).floating {
        card(ui, margin)
    } else {
        Frame::new().inner_margin(margin)
    }
}

pub fn link_color(ui: &Ui) -> Color32 {
    match ui.visuals().dark_mode {
        true => rgb(0x00a8fc),
        false => rgb(0x0067c2),
    }
}

/// A color that somebody chose for a name, or the normal one for 0.
pub fn name_color(ui: &Ui, color: u32) -> Color32 {
    let (raised, text) = (ui.visuals().extreme_bg_color, ui.visuals().text_color());
    match color {
        0 => ui.visuals().strong_text_color(),
        color => readable(rgb(color), raised, text),
    }
}

/// Lets somebody choose a color out of a few, or any other. 0 is none.
pub fn choose_color(ui: &mut Ui, color: &mut u32) {
    const SWATCHES: [u32; 10] = [
        0, 0x1abc9c, 0x2ecc71, 0x3498db, 0x9b59b6, 0xe91e63, 0xf1c40f, 0xe67e22, 0xe74c3c, 0x607d8b,
    ];
    ui.horizontal(|ui| {
        for swatch in SWATCHES {
            let (rect, response) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
            let label = match swatch {
                0 => "No color".into(),
                color => format!("#{color:06x}"),
            };
            response.widget_info(|| WidgetInfo::labeled(WidgetType::RadioButton, true, &label));
            if swatch == 0 {
                let stroke = Stroke::new(2.0, dim(ui));
                let painter = ui.painter();
                painter.rect_stroke(rect, 6, stroke, StrokeKind::Inside);
                painter.line_segment([rect.left_bottom(), rect.right_top()], stroke);
            } else {
                ui.painter().rect_filled(rect, 6, rgb(swatch));
            }
            if *color == swatch || response.has_focus() {
                let stroke = Stroke::new(2.0, ui.visuals().strong_text_color());
                let painter = ui.painter();
                painter.rect_stroke(rect.expand(3.0), 9, stroke, StrokeKind::Inside);
            }
            if response.on_hover_text(label).clicked() {
                *color = swatch;
            }
        }
        let [_, r, g, b] = color.to_be_bytes();
        let mut own = [r, g, b];
        if ui.color_edit_button_srgb(&mut own).changed() {
            *color = u32::from_be_bytes([0, own[0], own[1], own[2]]);
        }
    });
}

/// A switch with its name on the left.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let size = vec2(ui.available_width(), 34.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), *on, label));
    let visuals = ui.visuals();
    let (font, color) = (TextStyle::Body.resolve(ui.style()), visuals.text_color());
    let painter = ui.painter();
    painter.text(rect.left_center(), Align2::LEFT_CENTER, label, font, color);
    let moved = ui.ctx().animate_bool(response.id, *on);
    let track = Rect::from_min_size(rect.right_center() - vec2(44.0, 12.0), vec2(40.0, 24.0));
    let off = visuals.widgets.active.bg_fill;
    let track_color = off.lerp_to_gamma(rgb(0x23a55a), moved);
    painter.rect_filled(track, 12, track_color);
    let knob = track.left_center() + vec2(12.0 + 16.0 * moved, 0.0);
    painter.circle_filled(knob, 9.0, Color32::WHITE);
    if response.has_focus() {
        let stroke = Stroke::new(2.0, accent(ui));
        painter.rect_stroke(track.expand(3.0), 15, stroke, StrokeKind::Inside);
    }
    response
}

/// One line of a menu, with its picture on the right.
pub fn menu_item(ui: &mut Ui, label: &str, glyph: &str, color: Option<Color32>) -> bool {
    let color = color.unwrap_or(ui.visuals().text_color());
    let text = |t: &str| RichText::new(t).color(color);
    let button = egui::Button::new((text(label), egui::Atom::grow(), text(glyph)))
        .frame_when_inactive(false)
        .corner_radius(4)
        .min_size(vec2(ui.available_width(), 32.0));
    ui.scope(|ui| {
        ui.spacing_mut().button_padding.x = 8.0;
        ui.add(button).clicked()
    })
    .inner
}

/// An entry in a list of pages.
pub fn tab(ui: &mut Ui, name: &str, selected: bool) -> Response {
    let color = match selected {
        true => ui.visuals().strong_text_color(),
        false => dim(ui),
    };
    let label = RichText::new(name).color(color);
    let button = egui::Button::new((label, egui::Atom::grow()))
        .fill(match selected {
            true => ui.visuals().widgets.hovered.bg_fill,
            false => ui.visuals().widgets.inactive.bg_fill,
        })
        .frame_when_inactive(selected)
        .corner_radius(4)
        .min_size(vec2(ui.available_width(), 34.0));
    ui.add(button)
}

/// Black or white, whichever is easier to read on this color.
fn on(color: Color32) -> Color32 {
    if contrast(color, Color32::BLACK) > contrast(color, Color32::WHITE) {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

/// Corners of pictures and round buttons: from square to a circle.
fn corner(ui: &Ui, size: f32) -> f32 {
    size * (look(ui).rounding as f32 / 32.0).min(0.5)
}

/// The one important action in view.
pub fn primary(ui: &Ui, text: &str) -> egui::Button<'static> {
    let fill = fill(ui);
    egui::Button::new(bold(text).color(on(fill))).fill(fill)
}

/// A picture button. Only large ones have a background all the time. `label` is its tooltip and its name for screen readers.
pub fn icon(ui: &mut Ui, glyph: &str, label: &str, color: Option<Color32>, size: f32) -> Response {
    let color = color.unwrap_or(ui.visuals().text_color());
    let text = RichText::new(glyph).size(size * 0.6).color(color);
    ui.spacing_mut().button_padding = vec2(0.0, 0.0);
    let large = size > 32.0;
    let button = egui::Button::new((egui::Atom::grow(), text, egui::Atom::grow()))
        .gap(0.0)
        .min_size(vec2(size, size))
        .corner_radius(if large { corner(ui, size) } else { 6.0 })
        .frame_when_inactive(large);
    let response = ui.add(button);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    response.on_hover_text(label)
}

/// One entry in the list of servers. `unread` tells whether anything is new, and how much of it needs attention.
pub fn server(
    ui: &mut Ui,
    title: &str,
    hint: &str,
    here: bool,
    picture: Option<TextureHandle>,
    (unread, count): (bool, u32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, here, hint));
    let pointed = response.hovered() || response.has_focus();
    let active = here || pointed;
    // A circle turns into a rounded square.
    let turned = ui.ctx().animate_bool(response.id, active);
    let back = ui.visuals().extreme_bg_color;
    let fill = back.lerp_to_gamma(fill(ui), turned);
    let corner = corner(ui, 48.0) * (1.0 - turned / 3.0);
    ui.painter().rect_filled(rect, corner, fill);
    let words = title.split_whitespace().filter_map(|w| w.chars().next());
    let initials: String = words.take(2).flat_map(char::to_uppercase).collect();
    let color = if active {
        on(fill)
    } else {
        ui.visuals().text_color()
    };
    let font = FontId::proportional(18.0);
    match picture {
        Some(picture) => egui::Image::new(&picture)
            .corner_radius(corner)
            .paint_at(ui, rect),
        None => {
            let center = Align2::CENTER_CENTER;
            ui.painter()
                .text(rect.center(), center, initials, font, color);
        }
    }
    if count > 0 {
        let font = FontId::proportional(12.0);
        let text = ui
            .painter()
            .layout_no_wrap(count.to_string(), font, Color32::WHITE);
        let size = vec2((text.size().x + 10.0).max(18.0), 18.0);
        let pill = Align2::RIGHT_BOTTOM.anchor_size(rect.right_bottom() + vec2(4.0, 4.0), size);
        let painter = ui.painter();
        painter.rect_filled(pill.expand(3.0), 12, ui.visuals().panel_fill);
        painter.rect_filled(pill, 9, RED);
        let at = Align2::CENTER_CENTER.anchor_size(pill.center(), text.size());
        painter.galley(at.min, text, Color32::WHITE);
    }
    let height = match (here, pointed) {
        (true, _) => 40.0,
        (_, true) => 20.0,
        _ if unread => 8.0,
        _ => 0.0,
    };
    let id = response.id.with("mark");
    let height = ui.ctx().animate_value_with_time(id, height, 0.1);
    // Half of it is outside the window.
    let mark = Rect::from_center_size(rect.left_center() - vec2(12.0, 0.0), vec2(8.0, height));
    ui.painter()
        .rect_filled(mark, 4, ui.visuals().strong_text_color());
    response.on_hover_text(hint)
}

/// Behind the white first letter of those without a picture.
const COLORS: [u32; 6] = [0x5865f2, 0x5d6673, 0x248045, 0xa85c00, 0xda373c, 0xc2307a];

/// The color of somebody who chose none.
pub fn own_color(name: &str) -> Color32 {
    rgb(COLORS[name.bytes().map(usize::from).sum::<usize>() % COLORS.len()])
}

pub fn paint_avatar(
    ui: &Ui,
    rect: Rect,
    name: &str,
    picture: Option<TextureHandle>,
    ring: Option<Color32>,
) {
    let size = rect.width();
    let corner = corner(ui, size);
    let painter = ui.painter();
    if let Some(picture) = picture {
        egui::Image::new(&picture)
            .corner_radius(corner)
            .paint_at(ui, rect);
    } else {
        painter.rect_filled(rect, corner, own_color(name));
        let initial = name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string();
        let font = FontId::proportional(size * 0.5);
        let white = Color32::WHITE;
        painter.text(rect.center(), Align2::CENTER_CENTER, initial, font, white);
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
) -> Rect {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_avatar(ui, rect, name, picture, ring);
    rect
}

/// How somebody is, on the corner of their picture. `back` is what is behind the picture.
pub fn dot(ui: &Ui, picture: Rect, presence: Option<Presence>, back: Color32) {
    let size = picture.width();
    let at = picture.right_bottom() - vec2(size, size) * 0.13;
    let radius = size * 0.15;
    ui.painter().circle_filled(at, radius + 2.5, back);
    paint_presence(ui, at, radius, presence, back);
}

/// `None` is offline.
pub fn paint_presence(
    ui: &Ui,
    at: egui::Pos2,
    radius: f32,
    presence: Option<Presence>,
    back: Color32,
) {
    let painter = ui.painter();
    match presence {
        Some(Presence::Online) => {
            painter.circle_filled(at, radius, rgb(0x23a55a));
        }
        Some(Presence::Idle) => {
            painter.circle_filled(at, radius, GOLD);
            painter.circle_filled(at - vec2(radius, radius) * 0.45, radius * 0.75, back);
        }
        Some(Presence::DoNotDisturb) => {
            painter.circle_filled(at, radius, rgb(0xf23f43));
            let bar = Rect::from_center_size(at, vec2(radius * 1.2, radius * 0.45));
            painter.rect_filled(bar, 1, back);
        }
        Some(Presence::Invisible) | None => {
            painter.circle_stroke(at, radius * 0.75, (radius * 0.5, rgb(0x80848e)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_untouched_old_colors_change_and_only_once() {
        let refreshed = |theme, accent: [u8; 3]| {
            let old = serde_json::json!({ "theme": theme, "accent": accent, "zoom": 1.25 });
            let mut look: Look = serde_json::from_value(old).unwrap();
            look.refresh();
            assert_eq!(look.zoom, 1.25);
            look
        };
        let ember = [255, 148, 92];
        let mut look = refreshed(0, ember);
        assert_eq!((look.theme, look.accent), (5, ACCENTS[0].1));
        (look.theme, look.accent) = (0, ember);
        look.refresh();
        assert_eq!((look.theme, look.accent), (0, ember));
        assert_eq!(refreshed(1, ember).theme, 1);
        assert_eq!(refreshed(0, [1, 2, 3]).theme, 0);
    }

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
                assert!(contrast(accent, raised) >= 4.5, "{name}");
            }
        }
        for shade in 0..=255 {
            let gray = Color32::from_gray(shade);
            assert!(contrast(on(gray), gray) >= 4.5, "{shade}");
        }
        for color in COLORS.map(rgb).into_iter().chain([RED]) {
            assert!(contrast(Color32::WHITE, color) >= 4.5, "{color:?}");
        }
    }
}
