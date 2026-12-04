use web_sys::{Document, Element, Node};

fn doc() -> Document {
    web_sys::window().unwrap().document().unwrap()
}

fn make(tag: &str) -> Element {
    doc().create_element(tag).unwrap()
}

fn add(parent: &Node, child: &Node) {
    let _ = parent.append_child(child);
}

fn add_text(parent: &Node, text: &str) {
    if !text.is_empty() {
        add(parent, &doc().create_text_node(text));
    }
}

pub fn render(text: &str) -> Element {
    let root = make("div");
    root.set_class_name("md");
    let lines: Vec<&str> = text.lines().collect();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut list: Option<Element> = None;
    let mut i = 0;
    let flush = |paragraph: &mut Vec<&str>, root: &Element| {
        if !paragraph.is_empty() {
            let p = make("p");
            inline(&p, &paragraph.join("\n"));
            add(root, &p);
            paragraph.clear();
        }
    };
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if let Some(fence) = trimmed.strip_prefix("```") {
            flush(&mut paragraph, &root);
            list = None;
            let mut body = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                body.push(lines[i]);
                i += 1;
            }
            let block = make("div");
            block.set_class_name("code-block");
            let toolbar = make("div");
            toolbar.set_class_name("code-toolbar");
            let language = make("span");
            language.set_class_name("code-language");
            language.set_text_content(Some(if fence.trim().is_empty() {
                "代码"
            } else {
                fence.trim()
            }));
            let copy = make("button");
            copy.set_class_name("code-copy");
            copy.set_text_content(Some("复制"));
            let _ = copy.set_attribute("type", "button");
            let _ = copy.set_attribute("data-copy-code", "");
            let _ = copy.set_attribute("aria-label", "复制代码");
            add(&toolbar, &language);
            add(&toolbar, &copy);
            add(&block, &toolbar);
            let pre = make("pre");
            let code = make("code");
            code.set_text_content(Some(&body.join("\n")));
            add(&pre, &code);
            add(&block, &pre);
            add(&root, &block);
            i += 1;
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &root);
            list = None;
            i += 1;
            continue;
        }
        if trimmed.starts_with('|') && lines.get(i + 1).is_some_and(|next| is_separator(next)) {
            flush(&mut paragraph, &root);
            list = None;
            let wrap = make("div");
            wrap.set_class_name("table");
            let table = make("table");
            add_row(&table, trimmed, "th");
            i += 2;
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                add_row(&table, lines[i].trim_start(), "td");
                i += 1;
            }
            add(&wrap, &table);
            add(&root, &wrap);
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush(&mut paragraph, &root);
            list = None;
            let heading = make(if hashes <= 2 { "h3" } else { "h4" });
            inline(&heading, trimmed[hashes..].trim());
            add(&root, &heading);
            i += 1;
            continue;
        }
        if matches!(trimmed.trim_end(), "---" | "***" | "___") {
            flush(&mut paragraph, &root);
            list = None;
            add(&root, &make("hr"));
            i += 1;
            continue;
        }
        if let Some(quote) = trimmed.strip_prefix('>') {
            flush(&mut paragraph, &root);
            list = None;
            let block = make("blockquote");
            inline(&block, quote.trim_start());
            add(&root, &block);
            i += 1;
            continue;
        }
        if let Some((ordered, item)) = list_item(trimmed) {
            flush(&mut paragraph, &root);
            let tag = if ordered { "ol" } else { "ul" };
            let current = match &list {
                Some(current) if current.tag_name().eq_ignore_ascii_case(tag) => current.clone(),
                _ => {
                    let fresh = make(tag);
                    add(&root, &fresh);
                    list = Some(fresh.clone());
                    fresh
                }
            };
            let li = make("li");
            if line.len() - trimmed.len() >= 2 {
                li.set_class_name("nested");
            }
            inline(&li, item);
            add(&current, &li);
            i += 1;
            continue;
        }
        list = None;
        paragraph.push(line);
        i += 1;
    }
    flush(&mut paragraph, &root);
    root
}

fn is_separator(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('|')
        && line.contains('-')
        && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn add_row(table: &Element, line: &str, cell: &str) {
    let row = make("tr");
    let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
    for value in inner.split('|') {
        let cell = make(cell);
        inline(&cell, value.trim());
        add(&row, &cell);
    }
    add(table, &row);
}

fn list_item(line: &str) -> Option<(bool, &str)> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some((false, rest));
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let rest = &line[digits..];
    if digits > 0 && (rest.starts_with(". ") || rest.starts_with(") ")) {
        return Some((true, &rest[2..]));
    }
    None
}

fn inline(parent: &Element, text: &str) {
    let mut rest = text;
    let mut plain = String::new();
    while let Some(c) = rest.chars().next() {
        if c == '`'
            && let Some(end) = rest[1..].find('`')
        {
            add_text(parent, &std::mem::take(&mut plain));
            let code = make("code");
            code.set_text_content(Some(&rest[1..1 + end]));
            add(parent, &code);
            rest = &rest[end + 2..];
            continue;
        }
        if rest.starts_with("**")
            && let Some(end) = rest[2..].find("**").filter(|&end| end > 0)
        {
            add_text(parent, &std::mem::take(&mut plain));
            let strong = make("strong");
            inline(&strong, &rest[2..2 + end]);
            add(parent, &strong);
            rest = &rest[end + 4..];
            continue;
        }
        if c == '*'
            && let Some(end) = rest[1..].find('*')
            && end > 0
            && !rest[1..].starts_with(' ')
        {
            add_text(parent, &std::mem::take(&mut plain));
            let em = make("em");
            inline(&em, &rest[1..1 + end]);
            add(parent, &em);
            rest = &rest[end + 2..];
            continue;
        }
        if c == '['
            && let Some(close) = rest.find("](")
            && let Some(end) = rest[close + 2..].find(')')
        {
            let label = &rest[1..close];
            let url = &rest[close + 2..close + 2 + end];
            if !label.contains('[') && (url.starts_with("https://") || url.starts_with("http://")) {
                add_text(parent, &std::mem::take(&mut plain));
                let link = make("a");
                let _ = link.set_attribute("href", url);
                let _ = link.set_attribute("target", "_blank");
                let _ = link.set_attribute("rel", "noopener noreferrer");
                link.set_text_content(Some(label));
                add(parent, &link);
                rest = &rest[close + 3 + end..];
                continue;
            }
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    add_text(parent, &plain);
}
