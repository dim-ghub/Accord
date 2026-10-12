//! Formatted messages: a small, forgiving parser for the HTML subset Matrix uses
//! (`org.matrix.custom.html`), linkifying for plain text, and rendering with GPUI text runs.
//!
//! Supported: paragraphs and line breaks, bold, italics, underline, strikethrough, inline code,
//! code blocks, block quotes, lists, headings, links (matrix.to links become mention pills),
//! spoilers (click to reveal), inline images (custom emoji), `@room`, highlighted code and maths
//! (`data-mx-maths`, shown as Unicode).

use std::{collections::HashSet, ops::Range, rc::Rc, sync::Arc};

use gpui::{
    div, img, prelude::*, px, AnyElement, App, Font, FontStyle, FontWeight, Hsla, Image, InteractiveText, SharedString,
    StrikethroughStyle, StyledText, TextRun, UnderlineStyle, Window,
};

// ---- model ---------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
    /// Spoiler number within the message.
    pub spoiler: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Inline {
    Text(Span),
    /// An inline image (a custom emoji): `mxc://` source and alt text.
    Image {
        src: String,
        alt: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Para(Vec<Inline>),
    Heading(u8, Vec<Inline>),
    /// A code block and its language (`language-…` class), if given.
    Code(String, Option<String>),
    /// Display maths (`data-mx-maths` on a div), already turned into Unicode.
    Maths(String),
    Quote(Vec<Block>),
    List {
        ordered: bool,
        start: u32,
        items: Vec<Vec<Block>>,
    },
}

// ---- HTML parsing --------------------------------------------------------------------------

#[derive(Debug)]
enum Node {
    Text(String),
    El { tag: String, attrs: Vec<(String, String)>, children: Vec<Node> },
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = s.trim().char_indices().peekable();
    let s = s.trim();
    while let Some(&(start, c)) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut end = start;
        while let Some(&(i, c)) = chars.peek() {
            if c == '=' || c.is_whitespace() {
                break;
            }
            end = i + c.len_utf8();
            chars.next();
        }
        let name = s[start..end].to_ascii_lowercase();
        let mut value = String::new();
        if let Some(&(_, '=')) = chars.peek() {
            chars.next();
            match chars.peek().map(|&(_, c)| c) {
                Some(q @ ('"' | '\'')) => {
                    chars.next();
                    for (_, c) in chars.by_ref() {
                        if c == q {
                            break;
                        }
                        value.push(c);
                    }
                }
                _ => {
                    while let Some(&(_, c)) = chars.peek() {
                        if c.is_whitespace() {
                            break;
                        }
                        value.push(c);
                        chars.next();
                    }
                }
            }
        }
        if !name.is_empty() {
            out.push((name, decode_entities(&value)));
        }
    }
    out
}

/// An element still open while parsing: tag, attributes, children so far.
type OpenEl = (String, Vec<(String, String)>, Vec<Node>);

const VOID: [&str; 4] = ["br", "img", "hr", "input"];

fn parse_dom(html: &str) -> Vec<Node> {
    // A stack of open elements; text and closed elements attach to the top.
    let mut stack: Vec<OpenEl> = vec![(String::new(), Vec::new(), Vec::new())];
    let mut rest = html;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix("<!--") {
            rest = stripped.find("-->").map(|i| &stripped[i + 3..]).unwrap_or("");
            continue;
        }
        if rest.starts_with('<') {
            let Some(end) = rest.find('>') else {
                stack.last_mut().unwrap().2.push(Node::Text(decode_entities(rest)));
                break;
            };
            let inner = &rest[1..end];
            rest = &rest[end + 1..];
            if let Some(close) = inner.strip_prefix('/') {
                let tag = close.trim().to_ascii_lowercase();
                // Close up to the matching open tag, if there is one.
                if let Some(pos) = stack.iter().rposition(|(t, _, _)| *t == tag) {
                    while stack.len() > pos.max(1) {
                        let (t, a, c) = stack.pop().unwrap();
                        stack.last_mut().unwrap().2.push(Node::El { tag: t, attrs: a, children: c });
                    }
                }
                continue;
            }
            let self_closing = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let (tag, attrs) = match inner.find(char::is_whitespace) {
                Some(i) => (inner[..i].to_ascii_lowercase(), parse_attrs(&inner[i..])),
                None => (inner.to_ascii_lowercase(), Vec::new()),
            };
            if self_closing || VOID.contains(&tag.as_str()) {
                stack.last_mut().unwrap().2.push(Node::El { tag, attrs, children: Vec::new() });
            } else {
                stack.push((tag, attrs, Vec::new()));
            }
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            stack.last_mut().unwrap().2.push(Node::Text(decode_entities(&rest[..end])));
            rest = &rest[end..];
        }
    }
    while stack.len() > 1 {
        let (t, a, c) = stack.pop().unwrap();
        stack.last_mut().unwrap().2.push(Node::El { tag: t, attrs: a, children: c });
    }
    stack.pop().map(|s| s.2).unwrap_or_default()
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// Turns the DOM into blocks: inline content gathers into paragraphs.
struct Builder {
    blocks: Vec<Block>,
    para: Vec<Inline>,
    spoilers: usize,
}

impl Builder {
    fn flush(&mut self) {
        // Drop paragraphs that are only whitespace.
        let empty = self.para.iter().all(|i| matches!(i, Inline::Text(s) if s.text.trim().is_empty()));
        if !empty {
            let mut para = std::mem::take(&mut self.para);
            if let Some(Inline::Text(s)) = para.first_mut() {
                s.text = s.text.trim_start().to_owned();
            }
            if let Some(Inline::Text(s)) = para.last_mut() {
                s.text = s.text.trim_end().to_owned();
            }
            self.blocks.push(Block::Para(para));
        }
        self.para.clear();
    }

    fn text(&mut self, text: &str, style: &Span) {
        if text.is_empty() {
            return;
        }
        // HTML whitespace collapses (not inside <pre>, which is handled elsewhere).
        let mut t = String::with_capacity(text.len());
        let mut last_space = false;
        for c in text.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                if !last_space {
                    t.push(' ');
                }
                last_space = true;
            } else {
                t.push(c);
                last_space = false;
            }
        }
        if let Some(Inline::Text(prev)) = self.para.last_mut() {
            if (Span { text: String::new(), ..prev.clone() }) == (Span { text: String::new(), ..style.clone() }) {
                prev.text.push_str(&t);
                return;
            }
        }
        self.para.push(Inline::Text(Span { text: t, ..style.clone() }));
    }

    fn walk(&mut self, nodes: &[Node], style: &Span) {
        for n in nodes {
            match n {
                Node::Text(t) => self.text(t, style),
                Node::El { tag, attrs, children } => self.element(tag, attrs, children, style),
            }
        }
    }

    fn sub_blocks(&mut self, nodes: &[Node], style: &Span) -> Vec<Block> {
        let mut b = Builder { blocks: Vec::new(), para: Vec::new(), spoilers: self.spoilers };
        b.walk(nodes, style);
        b.flush();
        self.spoilers = b.spoilers;
        b.blocks
    }

    fn element(&mut self, tag: &str, attrs: &[(String, String)], children: &[Node], style: &Span) {
        let mut s = style.clone();
        // Maths: the attribute holds the TeX; the children are a fallback we replace.
        if let Some(tex) = attr(attrs, "data-mx-maths") {
            let text = crate::highlight::tex_to_unicode(tex);
            if tag == "div" {
                self.flush();
                self.blocks.push(Block::Maths(text));
            } else {
                self.para.push(Inline::Text(Span { text, italic: true, ..style.clone() }));
            }
            return;
        }
        match tag {
            // Reply fallbacks repeat the quoted message; the reply quote shows it already.
            "mx-reply" | "script" | "style" | "head" => {}
            "br" => self.para.push(Inline::Text(Span { text: "\n".into(), ..style.clone() })),
            "p" | "div" | "details" | "summary" | "table" | "tr" => {
                self.flush();
                self.walk(children, style);
                self.flush();
            }
            "hr" => self.flush(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                let level = tag[1..].parse().unwrap_or(3);
                let mut b = Builder { blocks: Vec::new(), para: Vec::new(), spoilers: self.spoilers };
                b.walk(children, &Span { bold: true, ..style.clone() });
                self.spoilers = b.spoilers;
                self.blocks.push(Block::Heading(level, b.para));
            }
            "pre" => {
                self.flush();
                fn raw(nodes: &[Node], out: &mut String) {
                    for n in nodes {
                        match n {
                            Node::Text(t) => out.push_str(t),
                            Node::El { tag, children, .. } => {
                                if tag == "br" {
                                    out.push('\n');
                                }
                                raw(children, out);
                            }
                        }
                    }
                }
                let mut code = String::new();
                raw(children, &mut code);
                let lang = children.iter().find_map(|n| match n {
                    Node::El { tag, attrs, .. } if tag == "code" => attr(attrs, "class").and_then(|c| {
                        c.split_whitespace().find_map(|c| c.strip_prefix("language-")).map(str::to_lowercase)
                    }),
                    _ => None,
                });
                self.blocks.push(Block::Code(code.trim_end_matches('\n').to_owned(), lang));
            }
            "blockquote" => {
                self.flush();
                let inner = self.sub_blocks(children, style);
                self.blocks.push(Block::Quote(inner));
            }
            "ul" | "ol" => {
                self.flush();
                let start = attr(attrs, "start").and_then(|v| v.parse().ok()).unwrap_or(1);
                let mut items = Vec::new();
                for c in children {
                    if let Node::El { tag, children, .. } = c {
                        if tag == "li" {
                            items.push(self.sub_blocks(children, style));
                        }
                    }
                }
                self.blocks.push(Block::List { ordered: tag == "ol", start, items });
            }
            "img" => {
                if let Some(src) = attr(attrs, "src").filter(|s| s.starts_with("mxc://")) {
                    let alt = attr(attrs, "alt").or(attr(attrs, "title")).unwrap_or_default().to_owned();
                    self.para.push(Inline::Image { src: src.to_owned(), alt });
                }
            }
            _ => {
                match tag {
                    "b" | "strong" => s.bold = true,
                    "i" | "em" => s.italic = true,
                    "u" | "ins" => s.underline = true,
                    "s" | "del" | "strike" => s.strike = true,
                    "code" => s.code = true,
                    "a" => s.link = attr(attrs, "href").map(ToOwned::to_owned),
                    "span" if attrs.iter().any(|(n, _)| n == "data-mx-spoiler") => {
                        s.spoiler = Some(self.spoilers);
                        self.spoilers += 1;
                    }
                    _ => {}
                }
                self.walk(children, &s);
            }
        }
    }
}

/// Parse a formatted (HTML) body.
pub fn parse_html(html: &str) -> Vec<Block> {
    let dom = parse_dom(html);
    let mut b = Builder { blocks: Vec::new(), para: Vec::new(), spoilers: 0 };
    b.walk(&dom, &Span::default());
    b.flush();
    b.blocks
}

/// A plain-text body: paragraphs, with web and Matrix links made clickable.
pub fn parse_plain(text: &str) -> Vec<Block> {
    let mut para = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            para.push(Inline::Text(Span { text: "\n".into(), ..Default::default() }));
        }
        para.extend(linkify(line));
    }
    vec![Block::Para(para)]
}

/// Split text into plain and link spans (http(s) URLs and matrix.to links).
pub fn linkify(text: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("https://").or_else(|| rest.find("http://")) {
        if i > 0 {
            out.push(Inline::Text(Span { text: rest[..i].to_owned(), ..Default::default() }));
        }
        let tail = &rest[i..];
        let mut end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        // Leave closing punctuation outside the link.
        while end > 0 && tail[..end].ends_with(['.', ',', ')', '!', '?', ':', ';', '"', '\'']) {
            end -= 1;
        }
        let url = &tail[..end];
        out.push(Inline::Text(Span { text: url.to_owned(), link: Some(url.to_owned()), ..Default::default() }));
        rest = &tail[end..];
    }
    if !rest.is_empty() {
        out.push(Inline::Text(Span { text: rest.to_owned(), ..Default::default() }));
    }
    out
}

/// Web links in a message (for previews), in order, without duplicates.
pub fn web_links(blocks: &[Block]) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(blocks: &[Block], out: &mut Vec<String>) {
        for b in blocks {
            match b {
                Block::Para(inl) | Block::Heading(_, inl) => {
                    for i in inl {
                        if let Inline::Text(Span { link: Some(l), .. }) = i {
                            if (l.starts_with("https://") || l.starts_with("http://"))
                                && !l.starts_with("https://matrix.to/")
                                && !out.contains(l)
                            {
                                out.push(l.clone());
                            }
                        }
                    }
                }
                Block::Quote(b) => walk(b, out),
                Block::List { items, .. } => items.iter().for_each(|i| walk(i, out)),
                Block::Code(..) | Block::Maths(_) => {}
            }
        }
    }
    walk(blocks, &mut out);
    out
}

// ---- rendering -----------------------------------------------------------------------------

/// What a click on a message's text asks for.
pub enum TextAction {
    Link(String),
    Spoiler(usize),
}

pub type OnTextAction = Rc<dyn Fn(TextAction, &mut Window, &mut App)>;
pub type ImageLookup = Rc<dyn Fn(&str, &mut App) -> Option<Arc<Image>>>;

pub struct RenderCtx {
    /// Element id prefix (unique per message).
    pub id: String,
    pub text_color: Hsla,
    pub link_color: Hsla,
    pub mention_bg: Hsla,
    pub code_bg: Hsla,
    /// Code colours: keyword, string, comment, number, function call.
    pub syntax: [Hsla; 5],
    /// Spoilers already revealed in this message.
    pub revealed: HashSet<usize>,
    pub on_action: OnTextAction,
    /// Look up an inline image (starts loading it if needed).
    pub image: ImageLookup,
}

fn is_mention(link: &str) -> bool {
    link.starts_with("https://matrix.to/#/@") || link.starts_with("https://matrix.to/#/%40")
}

/// One paragraph as text runs; images are split out as separate pieces.
fn render_inlines(
    inl: &[Inline],
    key: &str,
    ctx: &RenderCtx,
    size: f32,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let base: Font = window.text_style().font();
    let mut pieces: Vec<AnyElement> = Vec::new();
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut clicks: Vec<(Range<usize>, TextAction)> = Vec::new();
    let mut piece_no = 0;

    let flush =
        |text: &mut String,
         runs: &mut Vec<TextRun>,
         clicks: &mut Vec<(Range<usize>, TextAction)>,
         pieces: &mut Vec<AnyElement>,
         piece_no: &mut usize| {
            if text.is_empty() {
                return;
            }
            let styled = StyledText::new(SharedString::from(std::mem::take(text))).with_runs(std::mem::take(runs));
            let (ranges, actions): (Vec<_>, Vec<_>) = std::mem::take(clicks).into_iter().unzip();
            let actions: Rc<Vec<TextAction>> = Rc::new(actions);
            let on_action = ctx.on_action.clone();
            let el = InteractiveText::new(SharedString::from(format!("{}-{key}-{}", ctx.id, piece_no)), styled)
                .on_click(ranges, move |ix, window, cx| match &actions[ix] {
                    TextAction::Link(l) => on_action(TextAction::Link(l.clone()), window, cx),
                    TextAction::Spoiler(n) => on_action(TextAction::Spoiler(*n), window, cx),
                });
            pieces.push(el.into_any_element());
            *piece_no += 1;
        };

    for i in inl {
        match i {
            Inline::Text(s) => {
                let mention = s.link.as_deref().is_some_and(is_mention);
                // Mentions read as pills: " name " on the mention colour.
                let shown = if mention { format!("\u{2009}{}\u{2009}", s.text) } else { s.text.clone() };
                let start = text.len();
                text.push_str(&shown);
                let hidden = s.spoiler.is_some_and(|n| !ctx.revealed.contains(&n));
                let mut font = base.clone();
                if s.bold || mention {
                    font.weight = FontWeight::BOLD;
                }
                if s.italic {
                    font.style = FontStyle::Italic;
                }
                if s.code {
                    font.family = "monospace".into();
                }
                let color = if s.link.is_some() && !mention && !hidden { ctx.link_color } else { ctx.text_color };
                let background = if hidden {
                    Some(ctx.text_color)
                } else if mention {
                    Some(ctx.mention_bg)
                } else if s.code {
                    Some(ctx.code_bg)
                } else {
                    None
                };
                runs.push(TextRun {
                    len: shown.len(),
                    font,
                    color,
                    background_color: background,
                    underline: (s.underline || (s.link.is_some() && !mention)).then(|| UnderlineStyle {
                        thickness: px(1.),
                        color: Some(color),
                        wavy: false,
                    }),
                    strikethrough: s.strike.then(|| StrikethroughStyle { thickness: px(1.), color: Some(color) }),
                });
                if let Some(n) = s.spoiler {
                    clicks.push((start..text.len(), TextAction::Spoiler(n)));
                } else if let Some(l) = &s.link {
                    clicks.push((start..text.len(), TextAction::Link(l.clone())));
                }
            }
            Inline::Image { src, alt } => {
                flush(&mut text, &mut runs, &mut clicks, &mut pieces, &mut piece_no);
                let h = size * 1.4;
                pieces.push(match (ctx.image)(src, cx) {
                    Some(image) => img(image).h(px(h)).max_w(px(h * 4.)).flex_none().into_any_element(),
                    None => div().child(alt.clone()).into_any_element(),
                });
            }
        }
    }
    flush(&mut text, &mut runs, &mut clicks, &mut pieces, &mut piece_no);
    if pieces.len() == 1 {
        pieces.pop().unwrap()
    } else {
        div().flex().flex_wrap().items_end().children(pieces).into_any_element()
    }
}

fn render_blocks(blocks: &[Block], key: &str, ctx: &RenderCtx, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        let key = format!("{key}.{i}");
        out.push(match b {
            Block::Para(inl) => render_inlines(inl, &key, ctx, 15., window, cx),
            Block::Heading(level, inl) => {
                let size = match level {
                    1 => 22.,
                    2 => 20.,
                    3 => 18.,
                    _ => 16.,
                };
                div().text_size(px(size)).child(render_inlines(inl, &key, ctx, size, window, cx)).into_any_element()
            }
            Block::Code(code, lang) => {
                let base: Font = Font { family: "monospace".into(), ..window.text_style().font() };
                let run = |len: usize, color: Hsla, italic: bool| TextRun {
                    len,
                    font: Font { style: if italic { FontStyle::Italic } else { FontStyle::Normal }, ..base.clone() },
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let mut runs = Vec::new();
                let mut at = 0;
                for (range, tok) in crate::highlight::highlight(code, lang.as_deref()) {
                    if range.start > at {
                        runs.push(run(range.start - at, ctx.text_color, false));
                    }
                    let (color, italic) = match tok {
                        crate::highlight::Tok::Keyword => (ctx.syntax[0], false),
                        crate::highlight::Tok::String => (ctx.syntax[1], false),
                        crate::highlight::Tok::Comment => (ctx.syntax[2], true),
                        crate::highlight::Tok::Number => (ctx.syntax[3], false),
                        crate::highlight::Tok::Function => (ctx.syntax[4], false),
                    };
                    runs.push(run(range.len(), color, italic));
                    at = range.end;
                }
                if at < code.len() {
                    runs.push(run(code.len() - at, ctx.text_color, false));
                }
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(12.))
                    .bg(ctx.code_bg)
                    .text_size(px(13.))
                    .line_height(px(19.))
                    .child(StyledText::new(SharedString::from(code.clone())).with_runs(runs))
                    .into_any_element()
            }
            Block::Maths(text) => div()
                .w_full()
                .py(px(4.))
                .flex()
                .justify_center()
                .text_size(px(17.))
                .italic()
                .child(text.clone())
                .into_any_element(),
            Block::Quote(inner) => div()
                .pl(px(12.))
                .border_l_2()
                .border_color(ctx.link_color.opacity(0.6))
                .flex()
                .flex_col()
                .gap(px(4.))
                .children(render_blocks(inner, &key, ctx, window, cx))
                .into_any_element(),
            Block::List { ordered, start, items } => div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(items.iter().enumerate().map(|(n, item)| {
                    let marker = if *ordered { format!("{}.", *start as usize + n) } else { "•".into() };
                    div().flex().gap(px(8.)).child(div().flex_none().min_w(px(16.)).child(marker)).child(
                        div().flex_1().min_w(px(0.)).flex().flex_col().children(render_blocks(
                            item,
                            &format!("{key}-{n}"),
                            ctx,
                            window,
                            cx,
                        )),
                    )
                }))
                .into_any_element(),
        });
    }
    out
}

/// Render a message body.
pub fn render(blocks: &[Block], ctx: &RenderCtx, window: &mut Window, cx: &mut App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .text_size(px(15.))
        .line_height(px(22.))
        .text_color(ctx.text_color)
        .children(render_blocks(blocks, "b", ctx, window, cx))
        .into_any_element()
}

/// Whether a message mentions this user or the whole room (for highlighting).
pub fn mentions_me(blocks: &[Block], own_user: &str, plain: &str) -> bool {
    if plain.contains("@room") {
        return true;
    }
    let mut hit = false;
    fn walk(blocks: &[Block], own: &str, hit: &mut bool) {
        for b in blocks {
            match b {
                Block::Para(inl) | Block::Heading(_, inl) => {
                    for i in inl {
                        if let Inline::Text(Span { link: Some(l), .. }) = i {
                            if is_mention(l) && (l.ends_with(own) || l.contains(&own.replace('@', "%40"))) {
                                *hit = true;
                            }
                        }
                    }
                }
                Block::Quote(b) => walk(b, own, hit),
                Block::List { items, .. } => items.iter().for_each(|i| walk(i, own, hit)),
                Block::Code(..) | Block::Maths(_) => {}
            }
        }
    }
    walk(blocks, own_user, &mut hit);
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(inl: &[Inline]) -> Vec<(String, bool, bool, Option<String>)> {
        inl.iter()
            .filter_map(|i| match i {
                Inline::Text(s) => Some((s.text.clone(), s.bold, s.italic, s.link.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn parses_common_html() {
        let b = parse_html(
            "<p>Hi <b>there</b> <a href=\"https://x.org\">link</a> &amp; more</p><pre><code>let x = 1;\nx</code></pre>",
        );
        assert_eq!(b.len(), 2);
        let Block::Para(p) = &b[0] else { panic!() };
        assert_eq!(
            texts(p),
            vec![
                ("Hi ".into(), false, false, None),
                ("there".into(), true, false, None),
                (" ".into(), false, false, None),
                ("link".into(), false, false, Some("https://x.org".into())),
                (" & more".into(), false, false, None),
            ]
        );
        assert_eq!(b[1], Block::Code("let x = 1;\nx".into(), None));
    }

    #[test]
    fn drops_reply_fallback_and_reads_lists_and_spoilers() {
        let b = parse_html(
            "<mx-reply><blockquote>old</blockquote></mx-reply>ok<ul><li>one</li><li><i>two</i></li></ul><span data-mx-spoiler>secret</span>",
        );
        assert!(matches!(&b[0], Block::Para(p) if texts(p)[0].0 == "ok"));
        assert!(matches!(&b[1], Block::List { ordered: false, items, .. } if items.len() == 2));
        let Block::Para(p) = &b[2] else { panic!() };
        assert!(matches!(&p[0], Inline::Text(s) if s.spoiler == Some(0) && s.text == "secret"));
    }

    #[test]
    fn linkifies_plain_text() {
        let l = linkify("see https://example.org/a, ok");
        assert_eq!(l.len(), 3);
        assert!(matches!(&l[1], Inline::Text(s) if s.link.as_deref() == Some("https://example.org/a")));
    }
}
