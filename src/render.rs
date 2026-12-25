//! Markdown -> plain text plus style ranges. No GTK in here, so it can be
//! tested without a display. All offsets are in characters, as GTK counts them.

use pulldown_cmark::{BlockQuoteKind, Event, Options, Parser, Tag, TagEnd};
use std::collections::HashMap;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Deepest indentation that is still drawn.
pub const MAX_INDENT: u8 = 10;
/// Pango lays out a whole line at once, so a huge line would freeze the view.
const MAX_LINE: usize = 4_000;
/// The same goes for a line made of very many styled pieces.
const MAX_LINE_SPANS: usize = 300;
/// Every image is a widget of its own.
const MAX_IMAGES: usize = 300;
const MAX_CELL: usize = 4_000;
const MAX_PATHS: usize = 1_000;
/// Stop here: a small file can expand enormously (wide, padded tables).
const MAX_CHARS: i32 = 40_000_000;
const MAX_TABLE_CELLS: usize = 100_000;
/// Wider rows make lines that take GTK seconds each to lay out.
const MAX_TABLE_COLUMNS: usize = 40;
/// Characters of monospace text that fit the reading column.
const TABLE_WIDTH: usize = 84;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Heading(u8),
    Bold,
    Italic,
    Strike,
    Code,
    CodeBlock,
    /// First and last line of a code block, for padding.
    CodeTop,
    CodeBottom,
    Table,
    Quote,
    Link,
    Dim,
    Gap,
    Marker,
    Indent(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub start: i32,
    pub end: i32,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub start: i32,
    pub end: i32,
    pub url: String,
}

/// A local image; the character at `at` is a placeholder for the widget.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub at: i32,
    pub dest: String,
    pub alt: String,
}

/// A task list checkbox.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    /// Where the box is in the text.
    pub at: i32,
    /// Byte offset in the source of the character between the brackets.
    pub source: usize,
    pub done: bool,
}

/// Text that looks like a file path; whether it exists is not checked here.
#[derive(Clone, Debug, PartialEq)]
pub struct PathText {
    pub start: i32,
    pub end: i32,
    pub path: String,
}

#[derive(Default, Debug)]
pub struct Doc {
    pub text: String,
    pub chars: i32,
    pub spans: Vec<Span>,
    pub links: Vec<Link>,
    pub images: Vec<Image>,
    pub tasks: Vec<Task>,
    pub paths: Vec<PathText>,
    pub anchors: HashMap<String, i32>,
    line_len: usize,
    line_spans: usize,
}

impl Doc {
    pub fn link_at(&self, offset: i32) -> Option<&str> {
        self.links
            .iter()
            .find(|l| l.start <= offset && offset < l.end)
            .map(|l| l.url.as_str())
    }

    fn push(&mut self, s: &str) {
        for c in s.chars() {
            let c = match c {
                '\n' => {
                    self.line_len = 0;
                    self.line_spans = 0;
                    '\n'
                }
                '\r' => continue,
                '\t' => c,
                // Control characters, and the marks that make text display in
                // a different order from what it says.
                c if c.is_control() => '\u{FFFD}',
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => '\u{FFFD}',
                // GTK's own marker for embedded widgets.
                '\u{FFFC}' => '\u{FFFD}',
                c => c,
            };
            if self.line_len >= MAX_LINE || self.line_spans >= MAX_LINE_SPANS {
                self.text.push('\n');
                self.chars += 1;
                self.line_len = 0;
                self.line_spans = 0;
            }
            self.text.push(c);
            self.chars += 1;
            if c != '\n' {
                self.line_len += 1;
            }
        }
    }

    fn styled(&mut self, s: &str, style: Style) {
        let start = self.chars;
        self.push(s);
        self.span(start, style);
    }

    fn span(&mut self, start: i32, style: Style) {
        if self.chars > start {
            self.line_spans += 1;
            self.spans.push(Span { start, end: self.chars, style });
        }
    }

    /// Table cells are one line of bounded length.
    fn into_cell(mut self) -> Doc {
        self.text = self.text.replace(['\n', '\t'], " ");
        if self.chars as usize > MAX_CELL {
            self.text = self.text.chars().take(MAX_CELL).chain(['…']).collect();
            self.chars = MAX_CELL as i32 + 1;
            self.spans.retain(|s| s.end <= self.chars);
            self.links.retain(|l| l.end <= self.chars);
        }
        self
    }

    fn at_line_start(&self) -> bool {
        self.text.is_empty() || self.text.ends_with('\n')
    }
}

struct Table {
    rows: Vec<Vec<Doc>>,
    cells: usize,
    dropped: bool,
}

struct ImageTag {
    dest: String,
    alt: String,
}

#[derive(Default)]
struct Renderer {
    out: Doc,
    cell: Option<Doc>,
    table: Option<Table>,
    image: Option<ImageTag>,
    /// Start offsets of the open inline and container elements.
    starts: Vec<i32>,
    links: Vec<String>,
    lists: Vec<Option<u64>>,
    indent: usize,
    gap: bool,
    after_marker: bool,
    heading_text: Option<String>,
    slugs: HashMap<String, usize>,
}

pub fn render(source: &str) -> Doc {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut r = Renderer::default();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        if r.out.chars > MAX_CHARS {
            r.out.push("\n\n[The rest of this document is too large to show.]\n");
            break;
        }
        if let Event::TaskListMarker(done) = event {
            r.task(done, source, range);
        } else {
            r.event(event);
        }
    }
    r.out.paths = find_paths(&r.out);
    r.out
}

fn is_remote(dest: &str) -> bool {
    let head = dest.split(['/', '?', '#']).next().unwrap_or("");
    head.contains(':') || dest.starts_with("//")
}

impl Renderer {
    /// Where inline content goes. Writing any ends the "just after a list
    /// marker" state, so that the next block starts on its own line.
    fn sink(&mut self) -> &mut Doc {
        self.after_marker = false;
        self.cell.as_mut().unwrap_or(&mut self.out)
    }

    fn text(&mut self, s: &str) {
        if let Some(image) = &mut self.image {
            image.alt.push_str(s);
            return;
        }
        if let Some(h) = &mut self.heading_text {
            h.push_str(s);
        }
        self.sink().push(s);
    }

    fn open(&mut self) {
        let at = self.sink().chars;
        self.starts.push(at);
    }

    fn close(&mut self, style: Style) {
        let start = self.starts.pop().unwrap_or(0);
        self.sink().span(start, style);
    }

    /// Move to a fresh line, with a gap if the previous block wants one.
    fn block(&mut self) {
        if std::mem::take(&mut self.after_marker) {
            return;
        }
        if !self.out.at_line_start() {
            self.out.push("\n");
        }
        if std::mem::take(&mut self.gap) && self.out.chars > 0 {
            self.out.styled("\n", Style::Gap);
        }
    }

    fn indent_style(&self) -> Style {
        Style::Indent(self.indent.min(MAX_INDENT as usize) as u8)
    }

    fn task(&mut self, done: bool, source: &str, range: std::ops::Range<usize>) {
        let sink = self.sink();
        sink.push(if done { "☑ " } else { "☐ " });
        let at = sink.chars - 2;
        // Only a box spelled exactly "[ ]", "[x]" or "[X]" can be toggled.
        let marker = source.get(range.clone()).unwrap_or("");
        if let Some(open) = marker.find('[') {
            let inside = marker.as_bytes().get(open + 1..open + 3);
            if matches!(inside, Some([b' ' | b'x' | b'X', b']'])) {
                sink.tasks.push(Task { at, source: range.start + open + 1, done });
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => self.text(&t),
            Event::Code(t) => {
                if self.image.is_some() {
                    return self.text(&t);
                }
                self.open();
                self.text(&t);
                self.close(Style::Code);
            }
            Event::InlineHtml(t) => {
                let tag = t.trim_matches(['<', '>', '/', ' ']);
                if tag.eq_ignore_ascii_case("br") {
                    self.text(if self.cell.is_some() { " " } else { "\n" });
                } else if self.image.is_none() {
                    self.sink().styled(&t, Style::Dim);
                }
            }
            Event::Html(t) => self.sink().styled(&t, Style::Dim),
            Event::InlineMath(t) | Event::DisplayMath(t) => self.text(&t),
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.text(if self.cell.is_some() { " " } else { "\n" }),
            Event::Rule => {
                self.block();
                self.out.styled(&"─".repeat(48), Style::Dim);
                self.gap = true;
            }
            Event::TaskListMarker(_) => {}
            Event::FootnoteReference(name) => {
                let start = self.sink().chars;
                self.text(&format!("[{name}]"));
                let sink = self.sink();
                sink.span(start, Style::Link);
                let end = sink.chars;
                sink.links.push(Link { start, end, url: format!("#fn-{name}") });
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.block(),
            Tag::HtmlBlock => self.block(),
            Tag::Heading { .. } => {
                self.block();
                self.heading_text = Some(String::new());
                self.open();
            }
            Tag::BlockQuote(kind) => {
                self.block();
                self.indent += 1;
                self.open();
                let label = kind.map(|k| match k {
                    BlockQuoteKind::Note => "Note",
                    BlockQuoteKind::Tip => "Tip",
                    BlockQuoteKind::Important => "Important",
                    BlockQuoteKind::Warning => "Warning",
                    BlockQuoteKind::Caution => "Caution",
                });
                if let Some(label) = label {
                    self.out.styled(label, Style::Bold);
                } else {
                    // The first block inside is already on a fresh line.
                    self.after_marker = true;
                }
            }
            Tag::CodeBlock(_) | Tag::MetadataBlock(_) => {
                self.block();
                self.open();
            }
            Tag::List(first) => self.lists.push(first),
            Tag::Item => {
                self.block();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}.\t");
                        *n = n.saturating_add(1);
                        m
                    }
                    _ => ["•\t", "◦\t", "▪\t"][(self.lists.len().max(1) - 1).min(2)].to_string(),
                };
                self.out.styled(&marker, Style::Marker);
                // Paragraph attributes come from the start of a line, so an
                // indent opened after the marker only moves the later lines.
                self.indent += 1;
                self.open();
                self.after_marker = true;
            }
            Tag::FootnoteDefinition(name) => {
                self.block();
                let at = self.out.chars;
                self.out.anchors.insert(format!("fn-{name}"), at);
                self.out.styled(&format!("[{name}] "), Style::Dim);
                self.after_marker = true;
            }
            Tag::Table(_) => {
                self.block();
                self.table = Some(Table { rows: Vec::new(), cells: 0, dropped: false });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(Vec::new());
                }
            }
            Tag::TableCell => self.cell = Some(Doc::default()),
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough => self.open(),
            Tag::Link { dest_url, .. } => {
                self.open();
                self.links.push(dest_url.into_string());
            }
            Tag::Image { dest_url, .. } => {
                self.image = Some(ImageTag { dest: dest_url.into_string(), alt: String::new() });
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => {
                self.after_marker = false;
                self.gap = true;
            }
            TagEnd::Heading(level) => {
                let start = *self.starts.last().unwrap_or(&0);
                self.close(Style::Heading(level as u8));
                let slug = slug(&self.heading_text.take().unwrap_or_default());
                let n = self.slugs.entry(slug.clone()).or_insert(0);
                let key = if *n == 0 { slug } else { format!("{slug}-{n}") };
                *n += 1;
                self.out.anchors.entry(key).or_insert(start);
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.after_marker = false;
                let start = *self.starts.last().unwrap_or(&0);
                self.close(Style::Quote);
                let style = self.indent_style();
                self.out.span(start, style);
                self.indent -= 1;
                self.gap = true;
            }
            TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => {
                // Always own at least one line, so an empty block is visible.
                if !self.out.at_line_start() || self.starts.last() == Some(&self.out.chars) {
                    self.out.push("\n");
                }
                let start = *self.starts.last().unwrap_or(&0);
                self.close(Style::CodeBlock);
                let end = self.out.chars;
                let last = self.out.text[..self.out.text.len() - 1]
                    .chars()
                    .rev()
                    .take_while(|c| *c != '\n')
                    .count() as i32;
                let top = Span { start, end: start + 1, style: Style::CodeTop };
                let from = (end - 1 - last).max(start);
                self.out.spans.extend([top, Span { start: from, end, style: Style::CodeBottom }]);
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.gap = true;
                }
            }
            TagEnd::Item => {
                self.after_marker = false;
                let style = self.indent_style();
                self.close(style);
                self.indent -= 1;
            }
            TagEnd::FootnoteDefinition => {
                self.after_marker = false;
                self.gap = true;
            }
            TagEnd::TableCell => {
                if let (Some(cell), Some(t)) = (self.cell.take(), &mut self.table) {
                    match t.rows.last_mut() {
                        Some(row) if row.len() < MAX_TABLE_COLUMNS && t.cells < MAX_TABLE_CELLS => {
                            t.cells += 1;
                            row.push(cell.into_cell());
                        }
                        _ => t.dropped = true,
                    }
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    let budget = TABLE_WIDTH.saturating_sub(self.indent * 3).max(30);
                    draw_table(&mut self.out, t, budget);
                }
                self.gap = true;
            }
            TagEnd::Emphasis => self.close(Style::Italic),
            TagEnd::Strong => self.close(Style::Bold),
            TagEnd::Strikethrough => self.close(Style::Strike),
            TagEnd::Link => {
                let start = *self.starts.last().unwrap_or(&0);
                let url = self.links.pop().unwrap_or_default();
                self.close(Style::Link);
                let sink = self.sink();
                let end = sink.chars;
                sink.links.push(Link { start, end, url });
            }
            TagEnd::Image => self.end_image(),
            _ => {}
        }
    }

    fn end_image(&mut self) {
        let Some(ImageTag { dest, alt }) = self.image.take() else { return };
        let remote = is_remote(&dest);
        if !remote && self.cell.is_none() && self.out.images.len() < MAX_IMAGES {
            let sink = self.sink();
            let at = sink.chars;
            sink.push(" ");
            let at = at.max(sink.chars - 1);
            sink.line_spans += 1;
            self.out.images.push(Image { at, dest, alt });
            return;
        }
        let in_link = !self.links.is_empty();
        let label = if alt.trim().is_empty() { "image" } else { alt.trim() };
        let sink = self.sink();
        let start = sink.chars;
        sink.push(&format!("[image: {label}]"));
        sink.span(start, Style::Dim);
        // Never fetched; the reader can still choose to open it.
        if remote && !in_link {
            sink.span(start, Style::Link);
            let end = sink.chars;
            sink.links.push(Link { start, end, url: dest });
        }
    }
}

/// Paths in inline code (`src/main.rs`), and words anywhere that start like a
/// path (~/x, /x, ./x, ../x).
fn find_paths(doc: &Doc) -> Vec<PathText> {
    let chars: Vec<char> = doc.text.chars().collect();
    let mut found: Vec<PathText> = Vec::new();
    // Sorted, so that one pass over the text can skip what is taken.
    let mut taken: Vec<(i32, i32)> = doc.links.iter().map(|l| (l.start, l.end)).collect();
    taken.sort_unstable();
    let in_link = |start: i32, end: i32| {
        let i = taken.partition_point(|t| t.0 < end);
        taken[..i].iter().rev().take(4).any(|t| t.1 > start)
    };
    let rooted = |s: &str| {
        ["~/", "./", "../"].iter().any(|p| s.starts_with(p))
            || (s.starts_with('/') && s.len() > 1 && !s.starts_with("//"))
    };
    let mut code: Vec<(i32, i32)> = Vec::new();
    for span in doc.spans.iter().filter(|s| s.style == Style::Code) {
        let (start, end) = (span.start, span.end);
        if found.len() >= MAX_PATHS || end - start > 1_000 || in_link(start, end) {
            continue;
        }
        let path: String = chars[start as usize..end as usize].iter().collect();
        let relative = path.contains('/') && !path.contains(' ') && !path.contains("//");
        if rooted(&path) || path == "~" || relative {
            code.push((start, end));
            found.push(PathText { start, end, path });
        }
    }
    code.sort_unstable();
    let mut i = 0;
    while i < chars.len() && found.len() < MAX_PATHS {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let word_start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let (mut a, mut b) = (word_start, i);
        while a < b && "([{<\"'“‘".contains(chars[a]) {
            a += 1;
        }
        while a < b && ")]}>\"'”’.,;:!?".contains(chars[b - 1]) {
            b -= 1;
        }
        if b - a < 2 || b - a > 1_000 || !['/', '~', '.'].contains(&chars[a]) {
            continue;
        }
        let path: String = chars[a..b].iter().collect();
        let (start, end) = (a as i32, b as i32);
        let next = code.partition_point(|c| c.0 < end);
        let in_code = next > 0 && code[next - 1].1 > start;
        if rooted(&path) && !in_code && !in_link(start, end) {
            found.push(PathText { start, end, path });
        }
    }
    found
}

/// GitHub's rule for heading anchors.
fn slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Split into lines of at most `width` columns, as character ranges.
fn wrap(chars: &[char], width: usize) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let (mut start, mut used, mut space) = (0, 0, None);
    let mut i = 0;
    while i < chars.len() {
        let w = chars[i].width().unwrap_or(0);
        if used + w > width && i > start {
            let end = match space {
                Some(s) if s > start => s,
                _ => i,
            };
            lines.push((start, end));
            start = end;
            while start < chars.len() && chars[start] == ' ' {
                start += 1;
            }
            i = start;
            used = 0;
            space = None;
            continue;
        }
        if chars[i] == ' ' {
            space = Some(i);
        }
        used += w;
        i += 1;
    }
    if start < chars.len() || lines.is_empty() {
        lines.push((start, chars.len()));
    }
    lines
}

/// Shrink the widest columns until the table fits.
fn column_widths(natural: &[usize], budget: usize) -> Vec<usize> {
    let budget = budget.saturating_sub(3 * natural.len().saturating_sub(1));
    if natural.iter().sum::<usize>() <= budget {
        return natural.to_vec();
    }
    let mut order: Vec<usize> = (0..natural.len()).collect();
    order.sort_by_key(|&i| natural[i]);
    let mut widths = vec![0; natural.len()];
    let mut left = budget;
    for (done, &i) in order.iter().enumerate() {
        let share = left / (natural.len() - done);
        widths[i] = natural[i].min(share.max(6));
        left = left.saturating_sub(widths[i]);
    }
    widths
}

fn draw_table(out: &mut Doc, table: Table, budget: usize) {
    let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return;
    }
    let mut natural = vec![1; columns];
    for row in &table.rows {
        for (i, cell) in row.iter().enumerate() {
            natural[i] = natural[i].max(cell.text.width());
        }
    }
    let widths = column_widths(&natural, budget);
    let start = out.chars;
    // Rows past the cell limit are empty.
    let rows = table.rows.iter().take_while(|row| !row.is_empty());
    for (r, row) in rows.enumerate() {
        if out.chars > MAX_CHARS {
            break;
        }
        let row_start = out.chars;
        type Wrapped = (Vec<char>, Vec<(usize, usize)>);
        let cells: Vec<Wrapped> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let chars: Vec<char> = cell.text.chars().collect();
                let lines = wrap(&chars, widths[i]);
                (chars, lines)
            })
            .collect();
        let height = cells.iter().map(|(_, lines)| lines.len()).max().unwrap_or(1);
        for line in 0..height {
            for (i, (chars, lines)) in cells.iter().enumerate() {
                if i > 0 {
                    out.styled(" │ ", Style::Dim);
                }
                let (a, b) = lines.get(line).copied().unwrap_or((0, 0));
                let piece: String = chars[a..b].iter().collect();
                let at = out.chars;
                out.push(&piece);
                copy_styles(out, &row[i], a as i32, b as i32, at);
                if i + 1 < columns {
                    out.push(&" ".repeat(widths[i].saturating_sub(piece.width())));
                }
            }
            out.push("\n");
        }
        if r == 0 {
            out.span(row_start, Style::Bold);
            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            out.styled(&rule.join("─┼─"), Style::Dim);
            out.push("\n");
        }
    }
    if table.dropped {
        out.push("[Part of this table is too large to show.]\n");
    }
    out.span(start, Style::Table);
}

/// Carry the styles and links of `cell[a..b]` over to `out`, where it starts at `at`.
fn copy_styles(out: &mut Doc, cell: &Doc, a: i32, b: i32, at: i32) {
    let clip = |s: i32, e: i32| {
        let (s, e) = (s.max(a), e.min(b));
        (s < e).then(|| (s - a + at, e - a + at))
    };
    for span in &cell.spans {
        if let Some((start, end)) = clip(span.start, span.end) {
            out.spans.push(Span { start, end, style: span.style });
        }
    }
    for link in &cell.links {
        if let Some((start, end)) = clip(link.start, link.end) {
            out.links.push(Link { start, end, url: link.url.clone() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(doc: &Doc, start: i32, end: i32) -> String {
        doc.text.chars().skip(start as usize).take((end - start) as usize).collect()
    }

    fn styled(doc: &Doc, style: Style) -> Vec<String> {
        doc.spans
            .iter()
            .filter(|s| s.style == style)
            .map(|s| slice(doc, s.start, s.end))
            .collect()
    }

    fn check(doc: &Doc) {
        assert_eq!(doc.text.chars().count() as i32, doc.chars);
        for s in &doc.spans {
            assert!(0 <= s.start && s.start < s.end && s.end <= doc.chars, "{s:?}");
        }
        for l in &doc.links {
            assert!(0 <= l.start && l.start <= l.end && l.end <= doc.chars, "{l:?}");
        }
        for line in doc.text.lines() {
            assert!(line.chars().count() <= MAX_LINE);
        }
    }

    #[test]
    fn inline_styles_and_offsets_after_wide_text() {
        let d = render("日本 é **bold** _it_ `code` ~~no~~ [go](https://x.org)");
        check(&d);
        assert_eq!(styled(&d, Style::Bold), ["bold"]);
        assert_eq!(styled(&d, Style::Italic), ["it"]);
        assert_eq!(styled(&d, Style::Code), ["code"]);
        assert_eq!(styled(&d, Style::Strike), ["no"]);
        assert_eq!(slice(&d, d.links[0].start, d.links[0].end), "go");
        assert_eq!(d.link_at(d.links[0].start), Some("https://x.org"));
        assert_eq!(d.link_at(d.links[0].end), None);
    }

    #[test]
    fn blocks_are_separated() {
        let d = render("# A\n\npara\n\n- one\n- two\n  - deep\n\n1. x\n2. y\n\nend");
        check(&d);
        assert_eq!(d.text, "A\n\npara\n\n•\tone\n•\ttwo\n◦\tdeep\n\n1.\tx\n2.\ty\n\nend");
    }

    #[test]
    fn loose_list_and_code_in_item() {
        let d = render("- one\n\n- two\n\n  ```\n  code\n  ```\n\nafter");
        check(&d);
        assert_eq!(d.text, "•\tone\n\n•\ttwo\n\ncode\n\nafter");
        assert_eq!(styled(&d, Style::CodeBlock), ["code\n"]);
    }

    #[test]
    fn quotes() {
        let d = render("> hi\n>\n> there\n\n> [!WARNING]\n> careful");
        check(&d);
        assert_eq!(d.text, "hi\n\nthere\n\nWarning\ncareful");
    }

    #[test]
    fn control_and_bidi_characters_are_neutralised() {
        let d = render("a\x1b]52;c;eA==\x07b &#27;[31m \u{202E}evil\n\n```\n\x1b[0m\u{2066}\n```");
        check(&d);
        assert!(!d.text.chars().any(|c| c.is_control() && c != '\n' && c != '\t'));
        assert!(!d.text.contains(['\u{202E}', '\u{2066}']));
    }

    #[test]
    fn html_is_text() {
        let d = render("<script>alert(1)</script>\n\nhi <img src=x onerror=y> there<br>x");
        check(&d);
        assert!(d.text.contains("<script>alert(1)</script>"));
        assert!(d.text.contains("<img src=x onerror=y>"));
        assert!(d.images.is_empty());
        assert!(d.text.ends_with("there\nx"));
    }

    #[test]
    fn remote_images_become_links_and_local_ones_placeholders() {
        let d = render("![a](https://t.co/p.png) ![b](img/b.png) ![c](//h/x.png) ![d](data:image/png;base64,AA) ![e](file:///etc/x.png)");
        check(&d);
        assert_eq!(d.images.len(), 1);
        assert_eq!(d.images[0].dest, "img/b.png");
        assert_eq!(slice(&d, d.images[0].at, d.images[0].at + 1), " ");
        assert_eq!(d.links.len(), 4);
    }

    #[test]
    fn table_aligns_wraps_and_keeps_links() {
        let long = "word ".repeat(60);
        let d = render(&format!("| a | b |\n|---|---|\n| [日本](u) | {long} |\n| x | y |"));
        check(&d);
        let lines: Vec<&str> = d.text.lines().collect();
        assert!(lines.iter().all(|l| l.trim_end().width() <= TABLE_WIDTH));
        let bar = |l: &str| l[..l.find(['│', '┼']).unwrap()].width();
        assert!(lines.iter().all(|l| bar(l) == bar(lines[0])));
        assert_eq!(slice(&d, d.links[0].start, d.links[0].end), "日本");
    }

    #[test]
    fn oversized_tables_are_cut_and_say_so() {
        let row = |s: &str| format!("{}|\n", s.repeat(500));
        let d = render(&format!("{}{}{}", row("|a"), row("|-"), row("|b")));
        check(&d);
        assert!(d.text.contains("[Part of this table is too large to show.]"));
        assert!(d.text.lines().all(|l| l.chars().count() < 400));
        assert!(!render("|a|\n|-|\n|b|").text.contains("too large"));
    }

    #[test]
    fn crowded_lines_are_split() {
        for s in [
            "**a** `b` *c* ".repeat(5000),
            "[a](b.md) ".repeat(5000),
            "![x](y.png)".repeat(5000),
            format!("|a|\n|-|\n|{}|", "**a** `b` ".repeat(5000)),
        ] {
            let d = render(&s);
            check(&d);
            assert!(d.images.len() <= MAX_IMAGES);
            let mut from = 0;
            for line in d.text.split_inclusive('\n') {
                let to = from + line.chars().count() as i32;
                let n = d.spans.iter().filter(|s| from <= s.start && s.start < to).count();
                assert!(n <= MAX_LINE_SPANS + 10, "{n}");
                from = to;
            }
            for image in &d.images {
                assert_eq!(d.text.chars().nth(image.at as usize), Some(' '));
            }
        }
    }

    #[test]
    fn tasks_point_at_the_source() {
        let s = "é\n\n- [ ] a\n- [x] b\n  1. [X] c\n\n> - [ ] d\n\n[ ] not a task";
        let d = render(s);
        check(&d);
        let got: Vec<(char, u8, bool)> = d
            .tasks
            .iter()
            .map(|t| (d.text.chars().nth(t.at as usize).unwrap(), s.as_bytes()[t.source], t.done))
            .collect();
        assert_eq!(got, [('☐', b' ', false), ('☑', b'x', true), ('☑', b'X', true), ('☐', b' ', false)]);
        assert!(d.tasks.iter().all(|t| &s[t.source - 1..t.source] == "[" && &s[t.source + 1..t.source + 2] == "]"));
    }

    #[test]
    fn paths_are_found() {
        let d = render(
            "See /etc/my_file_x.conf, (~/a) and `src/main.rs` or `/a b/c` or `a/b.rs:12` or `https://y.org/z`. Not and/or, // or / or \
             https://x.org/a or `a b/c` or [/etc/link](https://x.org).\n\n```\ncd ../up\n```",
        );
        check(&d);
        let mut got: Vec<&str> = d.paths.iter().map(|p| p.path.as_str()).collect();
        got.sort_unstable();
        assert_eq!(got, ["../up", "/a b/c", "/etc/my_file_x.conf", "a/b.rs:12", "src/main.rs", "~/a"]);
        for p in &d.paths {
            assert_eq!(slice(&d, p.start, p.end), p.path);
        }
    }

    #[test]
    fn anchors() {
        let d = render("# Hello, World!\n\n## Same\n\n## Same\n\nx[^n]\n\n[^n]: note");
        check(&d);
        for key in ["hello-world", "same", "same-1", "fn-n"] {
            assert!(d.anchors.contains_key(key), "{key}");
        }
    }

    #[test]
    fn hostile_shapes_finish_quickly() {
        let t = std::time::Instant::now();
        let wide = format!("{}|\n{}|\n{}", "|a".repeat(3000), "|-".repeat(3000), "|b\n".repeat(3000));
        for s in [
            "> ".repeat(5000) + "x",
            (0..400).map(|i| "  ".repeat(i) + "- x\n").collect::<String>(),
            "a".repeat(2_000_000),
            "[".repeat(50_000),
            "*a_ ".repeat(50_000),
            wide,
            String::new(),
            "\0\u{FFFC}".into(),
            "```".into(),
            "---\na: b\n---\n".into(),
        ] {
            check(&render(&s));
        }
        assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    }
}
