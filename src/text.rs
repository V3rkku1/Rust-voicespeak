//! Links, mentions and simple formatting in messages.
// Skipped: a Markdown library. Chat needs six of its rules, and names to mention are not part of it.
use crate::theme::{accent, card};
use eframe::egui::{Label, RichText, Stroke, Ui, text_selection::LabelSelectionState, vec2};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Style {
    Plain,
    Bold,
    Italic,
    Code,
    /// Code on lines of its own.
    Block,
    Link,
    Mention,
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

/// Cuts a message into pieces without their marks. `names` are the people who can be mentioned.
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
            'h' if starts_word => link(rest).map(|t| (Style::Link, t, t.len())),
            '@' if starts_word => names
                .iter()
                .filter_map(|n| spelled(&rest[1..], n))
                .max()
                .map(|n| (Style::Mention, &rest[..=n], n + 1)),
            _ => None,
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

pub fn mentions(text: &str, name: &str) -> bool {
    text.contains('@')
        && parse(text, &[name])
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

/// The font has no bold letters, so draw them twice, a little apart.
fn bold(ui: &mut Ui, text: RichText) {
    let (at, galley, response) = Label::new(text.strong()).layout_in_ui(ui);
    let color = ui.visuals().strong_text_color();
    ui.painter()
        .galley(at + vec2(0.6, 0.0), galley.clone(), color);
    LabelSelectionState::label_text_selection(ui, &response, at, galley, color, Stroke::NONE);
}

pub fn show(ui: &mut Ui, text: &str, names: &[&str]) {
    let pieces = parse(text, names);
    if let [(Style::Plain, text)] = pieces[..] {
        ui.add(Label::new(text).wrap());
        return;
    }
    for part in pieces.chunk_by(|a, b| a.0 != Style::Block && b.0 != Style::Block) {
        if let [(Style::Block, code)] = part {
            card(ui, 8).fill(ui.visuals().code_bg_color).show(ui, |ui| {
                ui.add(Label::new(RichText::new(*code).monospace()).wrap());
            });
            continue;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            for (style, piece) in part {
                let label = RichText::new(*piece);
                let label = match style {
                    Style::Link => {
                        ui.hyperlink(*piece);
                        continue;
                    }
                    Style::Bold => {
                        bold(ui, label);
                        continue;
                    }
                    Style::Italic => label.italics(),
                    Style::Code => label.code(),
                    Style::Mention => label.strong().color(accent(ui)),
                    Style::Plain | Style::Block => label,
                };
                ui.label(label);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Style::*, *};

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
        assert!(mentions("hi @Ann!", "ann") && !mentions("hi @Bob", "ann"));
        assert_eq!(typing_mention("hi @Jo"), Some((4, "Jo")));
        assert_eq!(typing_mention("mail a@b"), None);
    }
}
