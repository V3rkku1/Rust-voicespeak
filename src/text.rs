//! Links, mentions and simple formatting in messages.
// Skipped: a Markdown library. Chat has its own rules, like spoilers and names to mention. Marks inside marks are text.
use crate::{
    emoji,
    theme::{accent, bold, card, dim, link_color},
};
use eframe::egui::{
    Color32, Frame, Hyperlink, Image, Label, Margin, RichText, Sense, TextureHandle, Ui, vec2,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Style {
    Plain,
    Bold,
    Italic,
    Underline,
    Strike,
    /// Hidden until it is clicked.
    Spoiler,
    Code,
    /// Code on lines of its own.
    Block,
    Link,
    Mention,
    Emoji,
    /// One of the server, with its colons.
    Own,
}

/// What a message can contain besides text.
pub struct Known<'a> {
    /// Of people and roles, and `:name:` for each emoji of the server.
    pub names: Vec<&'a str>,
    /// Finds the picture of `:name:`.
    pub picture: &'a dyn Fn(&str) -> Option<TextureHandle>,
}

/// What a line starts with decides how all of it looks.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    Text,
    /// From 1, the largest, to 3.
    Title(usize),
    Small,
    Quote,
    Item,
    Code,
}

const MARKS: [(&str, Line); 7] = [
    ("# ", Line::Title(1)),
    ("## ", Line::Title(2)),
    ("### ", Line::Title(3)),
    ("-# ", Line::Small),
    ("> ", Line::Quote),
    ("- ", Line::Item),
    ("* ", Line::Item),
];

/// Cuts a message into blocks of code, and runs of lines that look the same.
fn lines(text: &str) -> Vec<(Line, &str)> {
    let mut all = vec![];
    let mut rest = text;
    loop {
        let code = rest
            .split_once("```")
            .and_then(|(before, rest)| Some((before, rest.split_once("```")?)));
        let before = code.map_or(rest, |(before, _)| before);
        // Where the running paragraph starts, and where the line does.
        let (mut start, mut at) = (0, 0);
        for line in before.split('\n') {
            let mark = MARKS.iter().find(|(m, _)| line.starts_with(m));
            if let Some((mark, kind)) = mark.filter(|(m, _)| line.len() > m.len()) {
                all.push((Line::Text, &before[start..at]));
                all.push((*kind, &line[mark.len()..]));
                start = (at + line.len() + 1).min(before.len());
            }
            at = (at + line.len() + 1).min(before.len());
        }
        all.push((Line::Text, &before[start..]));
        let Some((_, (code, after))) = code else {
            break;
        };
        all.push((Line::Code, code.trim_matches('\n')));
        rest = after;
    }
    for (kind, text) in &mut all {
        if *kind == Line::Text {
            *text = text.trim_matches('\n');
        }
    }
    all.retain(|(_, text)| !text.is_empty());
    all
}

/// How many bytes of `text` spell `name`, whatever the case.
fn spelled(text: &str, name: &str) -> Option<usize> {
    let mut rest = text.chars();
    for c in name.chars() {
        if !rest.next()?.to_lowercase().eq(c.to_lowercase()) {
            return None;
        }
    }
    let ends = !rest.clone().next().is_some_and(char::is_alphanumeric);
    ends.then(|| text.len() - rest.as_str().len())
}

/// The text between two marks at the start of `text`, on one line.
fn between<'a>(text: &'a str, mark: &str) -> Option<&'a str> {
    let inner = text.strip_prefix(mark)?.split_once(mark)?.0;
    let tight = !inner.is_empty() && inner.trim() == inner && !inner.contains('\n');
    tight.then_some(inner)
}

fn link(text: &str) -> Option<&str> {
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|s| text.starts_with(s))?;
    let end = text.find(|c: char| c.is_whitespace() || "<>\"`".contains(c));
    let mut link = &text[..end.unwrap_or(text.len())];
    loop {
        // Punctuation after a link belongs to the sentence, and so does a bracket opened before it.
        let open = link.contains('(');
        let shorter = link.trim_end_matches(|c| ".,;:!?'*".contains(c) || c == ')' && !open);
        if shorter == link {
            break;
        }
        link = shorter;
    }
    (link.len() > scheme.len()).then_some(link)
}

/// Cuts a message into pieces without their marks. `names` are as in `Known`.
pub fn parse<'a>(text: &'a str, names: &[&str]) -> Vec<(Style, &'a str)> {
    let mut pieces = vec![];
    let (mut plain, mut at) = (0, 0);
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let starts_word = !text[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        // The piece, and how long it is with its marks.
        let found = match c {
            '`' if rest.starts_with("```") => rest[3..]
                .split_once("```")
                .map(|(code, _)| (Style::Block, code.trim_matches('\n'), code.len() + 6)),
            '`' => between(rest, "`").map(|t| (Style::Code, t, t.len() + 2)),
            '*' if rest.starts_with("**") => {
                between(rest, "**").map(|t| (Style::Bold, t, t.len() + 4))
            }
            '*' if starts_word => between(rest, "*").map(|t| (Style::Italic, t, t.len() + 2)),
            '_' if rest.starts_with("__") => {
                between(rest, "__").map(|t| (Style::Underline, t, t.len() + 4))
            }
            // The names of files and variables are full of these.
            '_' if starts_word => between(rest, "_")
                .filter(|t| !rest[t.len() + 2..].starts_with(char::is_alphanumeric))
                .map(|t| (Style::Italic, t, t.len() + 2)),
            '~' => between(rest, "~~").map(|t| (Style::Strike, t, t.len() + 4)),
            ':' => names
                .iter()
                .find(|n| n.len() > 2 && n.starts_with(':') && rest.starts_with(**n))
                .map(|n| (Style::Own, &rest[..n.len()], n.len())),
            '|' => between(rest, "||").map(|t| (Style::Spoiler, t, t.len() + 4)),
            'h' if starts_word => link(rest).map(|t| (Style::Link, t, t.len())),
            '@' if starts_word => names
                .iter()
                .filter_map(|n| spelled(&rest[1..], n))
                .max()
                .map(|n| (Style::Mention, &rest[..=n], n + 1)),
            _ => emoji::at_start(rest).map(|(_, length)| (Style::Emoji, &rest[..length], length)),
        };
        let Some((style, piece, length)) = found else {
            at += c.len_utf8();
            continue;
        };
        if plain < at {
            pieces.push((Style::Plain, &text[plain..at]));
        }
        pieces.push((style, piece));
        at += length;
        plain = at;
    }
    if plain < text.len() {
        pieces.push((Style::Plain, &text[plain..]));
    }
    pieces
}

/// Mentions of everybody.
pub const ALL: [&str; 2] = ["everyone", "here"];

/// Whether one of these is mentioned, or everybody.
pub fn mentions(text: &str, names: &[&str]) -> bool {
    text.contains('@')
        && parse(text, &[names, &ALL].concat())
            .iter()
            .any(|(s, _)| *s == Style::Mention)
}

/// Where a mention being typed at the end starts, and what there is of the name.
pub fn typing_mention(draft: &str) -> Option<(usize, &str)> {
    let (before, part) = draft.rsplit_once('@')?;
    let starts_word = !before
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    starts_word.then_some((before.len() + 1, part))
}

/// The same for the name of an emoji after a colon. The start is the one of the colon.
pub fn typing_emoji(draft: &str) -> Option<(usize, &str)> {
    let (before, part) = draft.rsplit_once(':')?;
    let named = |c: char| c.is_ascii_alphanumeric() || "_+-".contains(c);
    let starts_word = !before.ends_with(|c: char| c.is_alphanumeric() || c == ':');
    (starts_word && part.len() >= 2 && part.chars().all(named)).then_some((before.len(), part))
}

pub fn show(ui: &mut Ui, text: &str, known: &Known) {
    let names = &known.names[..];
    let pieces = parse(text, names);
    let only_emoji = |(style, piece): &(Style, &str)| match style {
        Style::Emoji | Style::Own => true,
        _ => piece.trim().is_empty(),
    };
    let inline = |ui: &mut Ui, pieces: &[_], look: &dyn Fn(RichText) -> RichText, size| {
        inline(ui, pieces, look, size, known.picture);
    };
    if !pieces.is_empty() && pieces.len() < 30 && pieces.iter().all(only_emoji) {
        return inline(ui, &pieces, &|label| label, 44.0);
    }
    for (line, text) in lines(text) {
        let pieces = parse(text, names);
        let faint = dim(ui);
        match line {
            Line::Text => inline(ui, &pieces, &|label| label, 20.0),
            Line::Title(level) => {
                let size = [24.0, 20.0, 17.0][level - 1];
                let title = |label: RichText| bold(label.text()).size(size);
                inline(ui, &pieces, &title, size * 1.2);
            }
            Line::Small => inline(ui, &pieces, &|label| label.small().color(faint), 15.0),
            Line::Quote => {
                let frame = Frame::new().inner_margin(Margin {
                    left: 14,
                    ..Margin::ZERO
                });
                let quote = frame.show(ui, |ui| inline(ui, &pieces, &|label| label, 20.0));
                // A little higher than the line, so that it touches the one of the next.
                let bar = quote.response.rect.expand2(vec2(0.0, 1.0));
                let bar = bar.with_max_x(bar.left() + 4.0);
                ui.painter()
                    .rect_filled(bar, 2, ui.visuals().widgets.active.bg_fill);
            }
            Line::Item => {
                ui.horizontal_top(|ui| {
                    ui.label("  •");
                    ui.vertical(|ui| inline(ui, &pieces, &|label| label, 20.0));
                });
            }
            Line::Code => {
                let frame = card(ui, 8)
                    .fill(ui.visuals().code_bg_color)
                    .corner_radius(4);
                frame.show(ui, |ui| {
                    ui.add(Label::new(RichText::new(text).monospace()).wrap());
                });
            }
        }
    }
}

/// Shows pieces of text one after the other. `look` changes those without a look of their own.
fn inline(
    ui: &mut Ui,
    pieces: &[(Style, &str)],
    look: impl Fn(RichText) -> RichText,
    emoji_size: f32,
    picture: &dyn Fn(&str) -> Option<TextureHandle>,
) {
    if let [(Style::Plain, text)] = pieces {
        ui.add(Label::new(look(RichText::new(*text))).wrap());
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        for (i, (style, piece)) in pieces.iter().enumerate() {
            let label = look(RichText::new(*piece));
            let label = match style {
                Style::Link => {
                    let label = label.color(link_color(ui));
                    ui.add(Hyperlink::from_label_and_url(label, *piece));
                    continue;
                }
                Style::Emoji => {
                    if let Some(i) = emoji::whole(piece) {
                        ui.add(emoji::image(ui, i, emoji_size))
                            .on_hover_text(format!(":{}:", emoji::ALL[i].name()));
                    }
                    continue;
                }
                Style::Own => match picture(piece) {
                    Some(picture) => {
                        let size = vec2(emoji_size, emoji_size);
                        ui.add(
                            Image::new(&picture)
                                .fit_to_exact_size(size)
                                .alt_text(*piece),
                        )
                        .on_hover_text(*piece);
                        continue;
                    }
                    // Still loading, or gone.
                    None => label,
                },
                Style::Spoiler => {
                    spoiler(ui, i, label);
                    continue;
                }
                Style::Bold => bold(*piece),
                Style::Italic => label.italics(),
                Style::Underline => label.underline(),
                Style::Strike => label.strikethrough(),
                Style::Code => label.code(),
                Style::Mention => label
                    .color(accent(ui))
                    .background_color(accent(ui).gamma_multiply(0.2)),
                Style::Plain | Style::Block => label,
            };
            ui.label(label);
        }
    });
}

fn spoiler(ui: &mut Ui, i: usize, label: RichText) {
    let id = ui.id().with(("spoiler", i));
    let shown = ui.data(|d| d.get_temp(id)).unwrap_or(false);
    let back = ui.visuals().widgets.active.bg_fill;
    let label = match shown {
        true => label.background_color(back.gamma_multiply(0.5)),
        false => label.color(Color32::TRANSPARENT).background_color(back),
    };
    if shown {
        ui.label(label);
        return;
    }
    // Text that cannot be selected, or copying would give it away.
    let cover = Label::new(label).selectable(false).sense(Sense::click());
    if ui.add(cover).on_hover_text("Show the spoiler").clicked() {
        ui.data_mut(|d| d.insert_temp(id, true));
    }
}

#[cfg(test)]
mod tests {
    use super::{Style::*, *};

    #[test]
    fn kinds_of_lines() {
        let text = "a\nb\n# big\n> one\n> two\n\n- x\n#no\n# \n```\n# code\n``` end";
        assert_eq!(
            lines(text),
            [
                (Line::Text, "a\nb"),
                (Line::Title(1), "big"),
                (Line::Quote, "one"),
                (Line::Quote, "two"),
                (Line::Item, "x"),
                (Line::Text, "#no\n# "),
                (Line::Code, "# code"),
                (Line::Text, " end"),
            ]
        );
        assert_eq!(lines("- ä"), [(Line::Item, "ä")]);
        assert!(lines("").is_empty() && lines("\n\n").is_empty());
    }

    #[test]
    fn formatting() {
        let names = ["Ann", "Ann Lee", "Örn"];
        let is = |text, pieces: &[(Style, &str)]| assert_eq!(parse(text, &names), pieces);
        is(
            "a **b** *c* `d*`",
            &[
                (Plain, "a "),
                (Bold, "b"),
                (Plain, " "),
                (Italic, "c"),
                (Plain, " "),
                (Code, "d*"),
            ],
        );
        is(
            "2 * 3 * 4, a*b*c, ** and ` alone",
            &[(Plain, "2 * 3 * 4, a*b*c, ** and ` alone")],
        );
        is("```\nlet a = *b*;\n```", &[(Block, "let a = *b*;")]);
        is(
            "see (https://a.example/x_(y)). ok",
            &[
                (Plain, "see ("),
                (Link, "https://a.example/x_(y))"),
                (Plain, ". ok"),
            ],
        );
        is(
            "(http://a.example), xhttp://b https://",
            &[
                (Plain, "("),
                (Link, "http://a.example"),
                (Plain, "), xhttp://b https://"),
            ],
        );
        is(
            "@ann lee and @ÖRN, not me@ann or @Anna",
            &[
                (Mention, "@ann lee"),
                (Plain, " and "),
                (Mention, "@ÖRN"),
                (Plain, ", not me@ann or @Anna"),
            ],
        );
        is("", &[]);
        is(
            "__a__ ~~b~~ ||c d|| _e_ snake_case_name _f_g ~ |",
            &[
                (Underline, "a"),
                (Plain, " "),
                (Strike, "b"),
                (Plain, " "),
                (Spoiler, "c d"),
                (Plain, " "),
                (Italic, "e"),
                (Plain, " snake_case_name _f_g ~ |"),
            ],
        );
        let own = parse(":cat: :dog: :cat", &["Ann", ":cat:"]);
        assert_eq!(own, [(Own, ":cat:"), (Plain, " :dog: :cat")]);
        is("hi 🔥`🔥`", &[(Plain, "hi "), (Emoji, "🔥"), (Code, "🔥")]);
        assert!(mentions("wake up @everyone", &["ann"]));
        assert!(mentions("@helper please", &["ann", "Helper"]));
        assert_eq!(typing_emoji("so :fir"), Some((3, "fir")));
        assert!(["12:30", ":f", "a :) b", "::ab"].map(typing_emoji) == [None; 4]);
        assert!(mentions("hi @Ann!", &["ann"]) && !mentions("hi @Bob", &["ann"]));
        assert_eq!(typing_mention("hi @Jo"), Some((4, "Jo")));
        assert_eq!(typing_mention("mail a@b"), None);
    }
}
