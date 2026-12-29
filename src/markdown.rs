use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownListItem {
    pub depth: usize,
    pub marker: String,
    pub task_state: i32, // 0=none, 1=unchecked, 2=checked
    pub inline_md: String,
    pub plain: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedBlock {
    Heading {
        level: u8,
        inline_md: String,
        plain: String,
    },
    Paragraph {
        inline_md: String,
        plain: String,
    },
    CodeBlock {
        lang: String,
        code: String,
    },
    Quote {
        inline_md: String,
        plain: String,
    },
    List {
        inline_md: String,
        plain: String,
        items: Vec<MarkdownListItem>,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        text: String,
    },
    Rule,
}

/// Escape CommonMark inline syntax characters in plain text runs so Slint's
/// StyledText parser preserves literal characters like `<T>`, `foo_bar_baz`,
/// and `*` instead of re-interpreting them as markup.
fn escape_inline_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '*' | '_' | '~' | '`' | '[' | ']' | '<' | '>' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn format_markdown_link_url(url: &str) -> String {
    if url.contains(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>')) {
        let safe = url.replace('<', "%3C").replace('>', "%3E");
        format!("<{safe}>")
    } else {
        url.to_string()
    }
}

fn push_inline_text_with_autolinks(md: &mut String, plain: &mut String, text: &str) {
    let mut rest = text;
    while rest.contains("https://") || rest.contains("http://") {
        // Pick earliest match between http:// and https://
        let pos = match (rest.find("https://"), rest.find("http://")) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => unreachable!(),
        };
        let (before, after) = rest.split_at(pos);
        // Only autolink at start or after whitespace / opening delimiter
        let boundary_ok = before.is_empty()
            || before
                .chars()
                .last()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '[' | '<' | '"' | '\''));
        push_inline_text(md, plain, before);
        if !boundary_ok {
            let scheme_len = if after.starts_with("https://") { 8 } else { 7 };
            push_inline_text(md, plain, &after[..scheme_len]);
            rest = &after[scheme_len..];
            continue;
        }
        let end_ws = after
            .find(|c: char| c.is_whitespace())
            .unwrap_or(after.len());
        let mut candidate = &after[..end_ws];
        while let Some(last) = candidate.chars().last() {
            if matches!(
                last,
                '.' | ','
                    | ';'
                    | ':'
                    | '!'
                    | '?'
                    | ')'
                    | ']'
                    | '。'
                    | '，'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
            ) {
                candidate = &candidate[..candidate.len() - last.len_utf8()];
            } else {
                break;
            }
        }
        let scheme_len = if candidate.starts_with("https://") {
            8
        } else {
            7
        };
        if candidate.len() <= scheme_len {
            push_inline_text(md, plain, &after[..end_ws]);
            rest = &after[end_ws..];
            continue;
        }
        plain.push_str(candidate);
        let safe = format_markdown_link_url(candidate);
        md.push('[');
        md.push_str(&escape_inline_markdown(candidate));
        md.push_str("](");
        md.push_str(&safe);
        md.push(')');
        rest = &after[candidate.len()..];
    }
    push_inline_text(md, plain, rest);
}

fn push_inline_text(md: &mut String, plain: &mut String, text: &str) {
    plain.push_str(text);
    md.push_str(&escape_inline_markdown(text));
}

pub fn parse_markdown_blocks(input: &str) -> Vec<ParsedBlock> {
    if input.trim().is_empty() {
        return Vec::new();
    }

    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(input, options);

    let mut blocks: Vec<ParsedBlock> = Vec::new();

    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();

    let mut heading_level: Option<u8> = None;
    let mut in_quote = false;
    let mut in_paragraph = false;
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut list_items: Vec<MarkdownListItem> = Vec::new();
    let mut item_md_buf = String::new();
    let mut item_plain_buf = String::new();
    let mut current_item_depth = 0usize;
    let mut current_item_marker = String::new();
    let mut current_item_task_state = 0i32;
    let mut in_list_item = false;

    let mut md_buf = String::new();
    let mut plain_buf = String::new();

    let mut in_table = false;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();
    let mut in_cell = false;

    let mut link_stack: Vec<String> = Vec::new();

    let flush_item = |list_items: &mut Vec<MarkdownListItem>,
                      item_md_buf: &mut String,
                      item_plain_buf: &mut String,
                      depth: usize,
                      marker: &mut String,
                      task_state: &mut i32,
                      in_list_item: &mut bool| {
        if !*in_list_item {
            return;
        }
        let imd = item_md_buf.trim().to_string();
        let iplain = item_plain_buf.trim().to_string();
        item_md_buf.clear();
        item_plain_buf.clear();
        let ts = *task_state;
        *task_state = 0;
        if !iplain.is_empty() || ts > 0 {
            list_items.push(MarkdownListItem {
                depth,
                marker: std::mem::take(marker),
                task_state: ts,
                inline_md: imd,
                plain: iplain,
            });
        } else {
            marker.clear();
        }
        *in_list_item = false;
    };

    let flush_text = |blocks: &mut Vec<ParsedBlock>,
                      md_buf: &mut String,
                      plain_buf: &mut String,
                      list_items: &mut Vec<MarkdownListItem>,
                      heading_level: &Option<u8>,
                      in_quote: bool,
                      has_list: bool| {
        let md = md_buf.trim().to_string();
        let plain = plain_buf.trim().to_string();
        md_buf.clear();
        plain_buf.clear();
        let items = std::mem::take(list_items);
        if plain.is_empty() && items.is_empty() {
            return;
        }
        if let Some(level) = *heading_level {
            blocks.push(ParsedBlock::Heading {
                level,
                inline_md: format!("**{md}**"),
                plain,
            });
        } else if in_quote {
            blocks.push(ParsedBlock::Quote {
                inline_md: md,
                plain,
            });
        } else if has_list || !items.is_empty() {
            blocks.push(ParsedBlock::List {
                inline_md: md,
                plain,
                items,
            });
        } else {
            blocks.push(ParsedBlock::Paragraph {
                inline_md: md,
                plain,
            });
        }
    };

    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::CodeBlock(kind) => {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        in_quote,
                        !list_stack.is_empty(),
                    );
                    in_code_block = true;
                    code_lang = match kind {
                        CodeBlockKind::Fenced(l) => {
                            l.split_whitespace().next().unwrap_or("").to_string()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    code_buf.clear();
                }
                Tag::Heading { level, .. } => {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        in_quote,
                        !list_stack.is_empty(),
                    );
                    heading_level = Some(level as u8);
                }
                Tag::Paragraph => {
                    if list_stack.is_empty() && !in_quote {
                        in_paragraph = true;
                    }
                }
                Tag::BlockQuote(_) => {
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        in_quote,
                        !list_stack.is_empty(),
                    );
                    in_quote = true;
                }
                Tag::List(start) => {
                    if list_stack.is_empty() {
                        flush_text(
                            &mut blocks,
                            &mut md_buf,
                            &mut plain_buf,
                            &mut list_items,
                            &heading_level,
                            in_quote,
                            false,
                        );
                    } else {
                        flush_item(
                            &mut list_items,
                            &mut item_md_buf,
                            &mut item_plain_buf,
                            current_item_depth,
                            &mut current_item_marker,
                            &mut current_item_task_state,
                            &mut in_list_item,
                        );
                        if !md_buf.ends_with('\n') {
                            md_buf.push('\n');
                            plain_buf.push('\n');
                        }
                    }
                    list_stack.push(start);
                }
                Tag::Item => {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                    let depth = list_stack.len().saturating_sub(1);
                    let indent = "  ".repeat(depth);
                    let marker = match list_stack.last_mut() {
                        Some(Some(n)) => {
                            let cur = *n;
                            *n += 1;
                            format!("{cur}.")
                        }
                        _ => "•".to_string(),
                    };
                    let prefix = format!("{indent}{marker} ");
                    if !md_buf.is_empty() && !md_buf.ends_with('\n') {
                        md_buf.push('\n');
                        plain_buf.push('\n');
                    }
                    md_buf.push_str(&prefix);
                    plain_buf.push_str(&prefix);
                    current_item_depth = depth;
                    current_item_marker = marker;
                    current_item_task_state = 0;
                    item_md_buf.clear();
                    item_plain_buf.clear();
                    in_list_item = true;
                }
                Tag::Table(_) => {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        in_quote,
                        !list_stack.is_empty(),
                    );
                    in_table = true;
                    table_rows.clear();
                }
                Tag::TableHead | Tag::TableRow => {
                    current_row.clear();
                }
                Tag::TableCell => {
                    in_cell = true;
                    current_cell.clear();
                }
                Tag::Strong => {
                    if !in_cell && heading_level.is_none() {
                        md_buf.push_str("**");
                        if in_list_item {
                            item_md_buf.push_str("**");
                        }
                    }
                }
                Tag::Emphasis => {
                    if !in_cell && heading_level.is_none() {
                        md_buf.push('*');
                        if in_list_item {
                            item_md_buf.push('*');
                        }
                    }
                }
                Tag::Strikethrough => {
                    if !in_cell && heading_level.is_none() {
                        md_buf.push_str("~~");
                        if in_list_item {
                            item_md_buf.push_str("~~");
                        }
                    }
                }
                Tag::Link { dest_url, .. } => {
                    if in_cell {
                        link_stack.push(dest_url.to_string());
                    } else {
                        link_stack.push(dest_url.to_string());
                        md_buf.push('[');
                        if in_list_item {
                            item_md_buf.push('[');
                        }
                    }
                }
                Tag::Image { dest_url, .. } => {
                    if !in_cell {
                        let url = dest_url.to_string();
                        let label = format!("[image: {url}]");
                        let esc = escape_inline_markdown(&label);
                        plain_buf.push_str(&label);
                        md_buf.push_str(&esc);
                        if in_list_item {
                            item_plain_buf.push_str(&label);
                            item_md_buf.push_str(&esc);
                        }
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::CodeBlock => {
                    in_code_block = false;
                    let code = code_buf.trim_end_matches('\n').to_string();
                    blocks.push(ParsedBlock::CodeBlock {
                        lang: std::mem::take(&mut code_lang),
                        code,
                    });
                    code_buf.clear();
                }
                TagEnd::Heading(_) => {
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        in_quote,
                        false,
                    );
                    heading_level = None;
                }
                TagEnd::Paragraph => {
                    if in_paragraph {
                        flush_text(
                            &mut blocks,
                            &mut md_buf,
                            &mut plain_buf,
                            &mut list_items,
                            &heading_level,
                            in_quote,
                            false,
                        );
                        in_paragraph = false;
                    } else if in_quote && list_stack.is_empty() {
                        md_buf.push('\n');
                        plain_buf.push('\n');
                    } else if in_list_item
                        && !item_plain_buf.ends_with('\n')
                        && !item_plain_buf.is_empty()
                    {
                        item_md_buf.push(' ');
                        item_plain_buf.push(' ');
                    }
                }
                TagEnd::BlockQuote(_) => {
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        true,
                        false,
                    );
                    in_quote = false;
                }
                TagEnd::Item => {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                }
                TagEnd::List(_) => {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                    list_stack.pop();
                    if list_stack.is_empty() {
                        flush_text(
                            &mut blocks,
                            &mut md_buf,
                            &mut plain_buf,
                            &mut list_items,
                            &heading_level,
                            in_quote,
                            true,
                        );
                    }
                }
                TagEnd::TableCell => {
                    in_cell = false;
                    current_row.push(current_cell.trim().to_string());
                    current_cell.clear();
                }
                TagEnd::TableHead | TagEnd::TableRow => {
                    if !current_row.is_empty() {
                        table_rows.push(std::mem::take(&mut current_row));
                    }
                }
                TagEnd::Table => {
                    in_table = false;
                    if !table_rows.is_empty() {
                        let rendered = format_table_text(&table_rows);
                        let headers = table_rows[0].clone();
                        let rows = if table_rows.len() > 1 {
                            table_rows[1..].to_vec()
                        } else {
                            Vec::new()
                        };
                        blocks.push(ParsedBlock::Table {
                            headers,
                            rows,
                            text: rendered,
                        });
                        table_rows.clear();
                    }
                }
                TagEnd::Strong => {
                    if !in_cell && heading_level.is_none() {
                        md_buf.push_str("**");
                        if in_list_item {
                            item_md_buf.push_str("**");
                        }
                    }
                }
                TagEnd::Emphasis => {
                    if !in_cell && heading_level.is_none() {
                        md_buf.push('*');
                        if in_list_item {
                            item_md_buf.push('*');
                        }
                    }
                }
                TagEnd::Strikethrough => {
                    if !in_cell && heading_level.is_none() {
                        md_buf.push_str("~~");
                        if in_list_item {
                            item_md_buf.push_str("~~");
                        }
                    }
                }
                TagEnd::Link => {
                    let url = link_stack.pop().unwrap_or_default();
                    if in_cell {
                        if current_cell.trim().is_empty() && !url.is_empty() {
                            current_cell.push_str(&url);
                        }
                    } else {
                        let formatted = format_markdown_link_url(&url);
                        let suffix = format!("]({formatted})");
                        md_buf.push_str(&suffix);
                        if in_list_item {
                            item_md_buf.push_str(&suffix);
                        }
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if in_code_block {
                    code_buf.push_str(&text);
                } else if in_cell {
                    current_cell.push_str(&text);
                } else if link_stack.is_empty() {
                    push_inline_text_with_autolinks(&mut md_buf, &mut plain_buf, &text);
                    if in_list_item {
                        push_inline_text_with_autolinks(
                            &mut item_md_buf,
                            &mut item_plain_buf,
                            &text,
                        );
                    }
                } else {
                    push_inline_text(&mut md_buf, &mut plain_buf, &text);
                    if in_list_item {
                        push_inline_text(&mut item_md_buf, &mut item_plain_buf, &text);
                    }
                }
            }
            Event::Code(code) => {
                if in_code_block {
                    code_buf.push_str(&code);
                } else if in_cell {
                    current_cell.push_str(&code);
                } else {
                    let formatted = if code.contains('`') {
                        format!("`` {code} ``")
                    } else {
                        format!("`{code}`")
                    };
                    plain_buf.push_str(&code);
                    md_buf.push_str(&formatted);
                    if in_list_item {
                        item_plain_buf.push_str(&code);
                        item_md_buf.push_str(&formatted);
                    }
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                if in_code_block {
                    code_buf.push_str(&html);
                } else if in_cell {
                    current_cell.push_str(&html);
                } else {
                    push_inline_text(&mut md_buf, &mut plain_buf, &html);
                    if in_list_item {
                        push_inline_text(&mut item_md_buf, &mut item_plain_buf, &html);
                    }
                }
            }
            Event::SoftBreak => {
                if in_code_block {
                    code_buf.push('\n');
                } else if in_cell {
                    current_cell.push(' ');
                } else {
                    // Join soft line wraps neatly for cleaner CJK/prose flow
                    let sep = " ";
                    md_buf.push_str(sep);
                    plain_buf.push_str(sep);
                    if in_list_item {
                        item_md_buf.push_str(sep);
                        item_plain_buf.push_str(sep);
                    }
                }
            }
            Event::HardBreak => {
                if in_code_block {
                    code_buf.push('\n');
                } else if in_cell {
                    current_cell.push(' ');
                } else {
                    md_buf.push('\n');
                    plain_buf.push('\n');
                    if in_list_item {
                        item_md_buf.push('\n');
                        item_plain_buf.push('\n');
                    }
                }
            }
            Event::Rule => {
                if !in_table {
                    flush_item(
                        &mut list_items,
                        &mut item_md_buf,
                        &mut item_plain_buf,
                        current_item_depth,
                        &mut current_item_marker,
                        &mut current_item_task_state,
                        &mut in_list_item,
                    );
                    flush_text(
                        &mut blocks,
                        &mut md_buf,
                        &mut plain_buf,
                        &mut list_items,
                        &heading_level,
                        in_quote,
                        !list_stack.is_empty(),
                    );
                    blocks.push(ParsedBlock::Rule);
                }
            }
            Event::TaskListMarker(checked) => {
                current_item_task_state = if checked { 2 } else { 1 };
                let marker = if checked { "[x] " } else { "[ ] " };
                plain_buf.push_str(marker);
            }
            _ => {}
        }
    }

    if in_code_block && !code_buf.is_empty() {
        blocks.push(ParsedBlock::CodeBlock {
            lang: code_lang,
            code: code_buf.trim_end_matches('\n').to_string(),
        });
    } else if in_table && !table_rows.is_empty() {
        let headers = table_rows[0].clone();
        let rows = if table_rows.len() > 1 {
            table_rows[1..].to_vec()
        } else {
            Vec::new()
        };
        blocks.push(ParsedBlock::Table {
            headers,
            rows,
            text: format_table_text(&table_rows),
        });
    } else {
        flush_item(
            &mut list_items,
            &mut item_md_buf,
            &mut item_plain_buf,
            current_item_depth,
            &mut current_item_marker,
            &mut current_item_task_state,
            &mut in_list_item,
        );
        flush_text(
            &mut blocks,
            &mut md_buf,
            &mut plain_buf,
            &mut list_items,
            &heading_level,
            in_quote,
            !list_stack.is_empty(),
        );
    }

    blocks
}

fn format_table_text(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let mut widths = vec![0usize; cols];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count().min(36));
        }
    }
    let mut out = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        for c_idx in 0..cols {
            if c_idx > 0 {
                out.push_str("  │  ");
            }
            let cell = row.get(c_idx).map(|s| s.as_str()).unwrap_or("");
            let pad = widths[c_idx].saturating_sub(cell.chars().count());
            out.push_str(cell);
            for _ in 0..pad {
                out.push(' ');
            }
        }
        out.push('\n');
        if r_idx == 0 && rows.len() > 1 {
            for (c_idx, w) in widths.iter().enumerate() {
                if c_idx > 0 {
                    out.push_str("──┼──");
                }
                for _ in 0..*w {
                    out.push('─');
                }
            }
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

/// Convert inline markdown to Slint StyledText with guaranteed non-panicking fallback.
pub fn to_slint_styled_text(inline_md: &str, plain: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(inline_md)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(plain))
}
