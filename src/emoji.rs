//! Color emoji. The fonts have only plain ones, so these are pictures cut out of one sheet.
// Skipped: skin tones, which are shown without.
use crate::theme::{dim, heading};
use eframe::egui::{
    self, Button, Color32, ColorImage, Context, Image, Margin, Rect, Response, RichText, Sense,
    TextEdit, TextureHandle, TextureOptions, Ui, WidgetInfo, WidgetType, load::SizedTexture, pos2,
    vec2,
};
use std::{
    collections::HashMap,
    sync::{LazyLock, OnceLock},
};

pub struct Emoji {
    pub text: &'static str,
    names: &'static str,
    group: usize,
}

impl Emoji {
    pub fn name(&self) -> &'static str {
        self.names.split(' ').next().unwrap_or_default()
    }
}

const GROUPS: [&str; 9] = [
    "Smileys",
    "People",
    "Nature",
    "Food",
    "Activities",
    "Travel",
    "Objects",
    "Symbols",
    "Flags",
];

/// In the order of the sheet.
pub static ALL: LazyLock<Vec<Emoji>> = LazyLock::new(|| {
    let lines = include_str!("../assets/emoji.txt").lines();
    lines
        .filter_map(|line| {
            let mut parts = line.split('\t');
            Some(Emoji {
                text: parts.next()?,
                names: parts.next()?,
                group: parts.next()?.parse().ok()?,
            })
        })
        .collect()
});

static BY_TEXT: LazyLock<HashMap<String, usize>> = LazyLock::new(|| {
    let plain = |(i, e): (usize, &Emoji)| (plain(e.text), i);
    ALL.iter().enumerate().map(plain).collect()
});

/// Asks for the colored version of a sign that also exists as text.
const COLORED: char = '\u{fe0f}';

/// Without that mark and without skin tones.
fn plain(text: &str) -> String {
    let extra = |c| c == COLORED || ('\u{1f3fb}'..='\u{1f3ff}').contains(&c);
    text.chars().filter(|c| !extra(*c)).collect()
}

/// The emoji that `text` starts with: its position, and how many bytes it takes.
pub fn at_start(text: &str) -> Option<(usize, usize)> {
    let mut chars = text.chars();
    let first = chars.next()?;
    let key = first.is_ascii()
        && chars
            .next()
            .is_some_and(|c| c == COLORED || c == '\u{20e3}');
    // This runs for every letter on screen, so most of them have to end here.
    if (first.is_ascii() || first.is_alphabetic()) && !key {
        return None;
    }
    let ends: Vec<_> = text
        .char_indices()
        .take(14)
        .map(|(i, c)| i + c.len_utf8())
        .collect();
    let (i, end) = ends
        .into_iter()
        .rev()
        .find_map(|end| Some((*BY_TEXT.get(&plain(&text[..end]))?, end)))?;
    // Arrows and signs like © are text unless they ask for color.
    let sign = first < '\u{2600}' && ALL[i].text.contains(COLORED);
    (!sign || text[..end].contains(COLORED)).then_some((i, end))
}

/// The one emoji that is all of `text`.
pub fn whole(text: &str) -> Option<usize> {
    BY_TEXT.get(&plain(text)).copied()
}

/// Positions of those whose names contain `part`, best first.
pub fn search(part: &str) -> Vec<usize> {
    let part = part
        .trim()
        .trim_matches(':')
        .to_lowercase()
        .replace(' ', "_");
    let mut found: Vec<_> = (0..ALL.len())
        .filter(|i| ALL[*i].names.contains(&part))
        .collect();
    found.sort_by_key(|i| {
        let names = ALL[*i].names.split(' ').filter(|n| n.contains(&part));
        names.map(|n| (!n.starts_with(&part), n.len())).min()
    });
    found
}

/// The emoji with this name, without colons.
pub fn named(name: &str) -> Option<&'static Emoji> {
    ALL.iter().find(|e| e.names.split(' ').any(|n| n == name))
}

/// Turns `:fire:` into the emoji.
pub fn replace_names(text: &str) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some((before, after)) = rest.split_once(':') {
        out += before;
        let named = after
            .split_once(':')
            .and_then(|(name, after)| Some((named(name)?.text, after)));
        match named {
            Some((emoji, after)) => {
                out += emoji;
                rest = after;
            }
            None => {
                out.push(':');
                rest = after;
            }
        }
    }
    out + rest
}

fn sheet(ctx: &Context) -> &'static TextureHandle {
    static SHEET: OnceLock<TextureHandle> = OnceLock::new();
    SHEET.get_or_init(|| {
        let file = include_bytes!("../assets/emoji.png");
        let sheet = image::load_from_memory(file).expect("part of the app");
        let sheet = sheet.into_rgba8();
        let size = [sheet.width() as usize, sheet.height() as usize];
        let sheet = ColorImage::from_rgba_unmultiplied(size, &sheet);
        let options = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
        ctx.load_texture("emoji", sheet, options)
    })
}

pub fn image(ui: &Ui, index: usize, size: f32) -> Image<'static> {
    // As in the sheet: columns, pixels from one to the next, and empty pixels around each.
    const COLUMNS: usize = 44;
    const CELL: f32 = 48.0;
    const GAP: f32 = 2.0;
    let sheet = sheet(ui.ctx());
    let at = vec2((index % COLUMNS) as f32, (index / COLUMNS) as f32) * CELL + vec2(GAP, GAP);
    let art = Rect::from_min_size(pos2(at.x, at.y), vec2(CELL, CELL) - vec2(GAP, GAP) * 2.0);
    let all = sheet.size_vec2();
    let uv = Rect::from_min_max(
        pos2(art.min.x / all.x, art.min.y / all.y),
        pos2(art.max.x / all.x, art.max.y / all.y),
    );
    Image::new(SizedTexture::new(sheet.id(), vec2(size, size)))
        .fit_to_exact_size(vec2(size, size))
        .alt_text(ALL[index].text)
        .uv(uv)
}

/// A button with only an emoji on it.
pub fn button(ui: &mut Ui, index: usize, size: f32, label: &str) -> Response {
    ui.spacing_mut().button_padding = vec2(0.0, 0.0);
    let picture = image(ui, index, size * 0.7);
    let button = Button::new((egui::Atom::grow(), picture, egui::Atom::grow()))
        .gap(0.0)
        .min_size(vec2(size, size))
        .corner_radius(6)
        .frame_when_inactive(false);
    let response = ui.add(button);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
    response.on_hover_text(label)
}

/// A button with a picture of the server, or with nothing while it loads.
pub fn own_button(
    ui: &mut Ui,
    picture: Option<&TextureHandle>,
    size: f32,
    label: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
    if response.hovered() || response.has_focus() {
        let fill = ui.visuals().widgets.hovered.bg_fill;
        ui.painter().rect_filled(rect, 6, fill);
    }
    if let Some(picture) = picture {
        let inside = rect.shrink(size * 0.1);
        let own = picture.size_vec2();
        let fit = own * (inside.width() / own.x).min(inside.height() / own.y);
        Image::new(picture).paint_at(ui, Rect::from_center_size(rect.center(), fit));
    }
    response.on_hover_text(label)
}

/// Where a part of a name is typed. Tells whether Enter was pressed.
pub fn search_field(ui: &mut Ui, part: &mut String, hint: &str) -> bool {
    let edit = TextEdit::singleline(part)
        .hint_text(hint)
        .desired_width(f32::INFINITY);
    let edit = ui.add(edit.margin(Margin::symmetric(10, 8)));
    // Before the focus comes back, which hides that Enter took it.
    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if ui.memory(|m| m.focused().is_none()) {
        edit.request_focus();
    }
    enter
}

/// Everything to choose from. Returns what was clicked. `own` are the ones of the server, with their names.
pub fn picker(
    ui: &mut Ui,
    part: &mut String,
    own: &[(String, Option<TextureHandle>)],
) -> Option<String> {
    const COLUMNS: usize = 9;
    const CELL: f32 = 40.0;
    ui.set_width(COLUMNS as f32 * CELL + 12.0);
    let enter = search_field(ui, part, "Find the perfect emoji");
    let groups: Vec<(&str, Vec<usize>)> = if part.trim().is_empty() {
        let of = |g| (0..ALL.len()).filter(|i| ALL[*i].group == g).collect();
        GROUPS
            .iter()
            .enumerate()
            .map(|(g, name)| (*name, of(g)))
            .collect()
    } else {
        vec![("Found", search(part))]
    };
    let wanted = part.trim().trim_matches(':').to_lowercase();
    let own: Vec<_> = own.iter().filter(|(n, _)| n.contains(&wanted)).collect();
    if groups[0].1.is_empty() && own.is_empty() {
        ui.label(RichText::new("No emoji has that name").color(dim(ui)));
    }
    let mut chosen = None;
    if enter {
        let first = groups[0].1.first().map(|i| ALL[*i].text.to_string());
        chosen = own.first().map(|(name, _)| format!(":{name}:")).or(first);
    }
    let area = egui::ScrollArea::vertical().auto_shrink(false);
    area.id_salt(part.is_empty()).show(ui, |ui| {
        if !own.is_empty() {
            heading(ui, "This server");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for (name, picture) in own {
                    let name = format!(":{name}:");
                    if own_button(ui, picture.as_ref(), CELL, &name).clicked() {
                        chosen = Some(name);
                    }
                }
            });
        }
        for (name, all) in groups {
            heading(ui, name);
            let rows = all.len().div_ceil(COLUMNS);
            let size = vec2(COLUMNS as f32, rows as f32) * CELL;
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            for (n, i) in all.into_iter().enumerate() {
                let at = vec2((n % COLUMNS) as f32, (n / COLUMNS) as f32) * CELL;
                let cell = Rect::from_min_size(rect.min + at, vec2(CELL, CELL));
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                let name = format!(":{}:", ALL[i].name());
                let response = ui.interact(cell, ui.id().with(i), Sense::click());
                response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));
                let fill = match response.hovered() || response.has_focus() {
                    true => ui.visuals().widgets.hovered.bg_fill,
                    false => Color32::TRANSPARENT,
                };
                ui.painter().rect_filled(cell, 6, fill);
                image(ui, i, 30.0).paint_at(ui, cell.shrink(5.0));
                if response.on_hover_text(name).clicked() {
                    chosen = Some(ALL[i].text.into());
                }
            }
        }
    });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finding() {
        let name = |text| at_start(text).map(|(i, length)| (ALL[i].name(), length));
        assert_eq!(name("🔥 hot"), Some(("fire", 4)));
        assert_eq!(name("❤"), Some(("heart", 3)));
        assert_eq!(name("❤\u{fe0f}!"), Some(("heart", 6)));
        assert_eq!(name("👍🏽"), Some(("+1", 8)));
        assert_eq!(name("🇫🇮🇫🇮").unwrap().1, 8);
        assert_eq!(name("1\u{fe0f}\u{20e3}").unwrap().0, "one");
        for text in ["", "a", "1", "10", "#a", "©", "→", "ä", "ж", "—"] {
            assert_eq!(name(text), None, "{text}");
        }
        assert_eq!(ALL.len(), 1906);
        assert!(voicespeak::REACTIONS.iter().all(|r| whole(r).is_some()));
        assert!(["fir", ":fire:"].map(|part| ALL[search(part)[0]].name()) == ["fire"; 2]);
        assert_eq!(
            replace_names("a :fire: at 12:30:45 :nope: :"),
            "a 🔥 at 12:30:45 :nope: :"
        );
    }
}
