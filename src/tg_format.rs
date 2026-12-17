//! Markdown from models → the small HTML Telegram understands (bold, italic,
//! code, links). Anything else is shown as plain, escaped text.

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Find `close` in `s` from `from`, not right after a space (so "2 * 3 * 4" stays).
fn closing(s: &[char], from: usize, close: &[char]) -> Option<usize> {
    let mut i = from;
    while i + close.len() <= s.len() {
        if s[i..i + close.len()] == *close && i > from && !s[i - 1].is_whitespace() {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn inline(line: &str) -> String {
    let c: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let text = |a: usize, b: usize| c[a..b].iter().collect::<String>();
    while i < c.len() {
        let rest_starts = |p: &str| c[i..].iter().take(p.chars().count()).copied().eq(p.chars());
        let open_ok = |n: usize| c.get(i + n).is_some_and(|ch| !ch.is_whitespace());
        if c[i] == '`' {
            if let Some(j) = c[i + 1..].iter().position(|&x| x == '`') {
                out.push_str(&format!("<code>{}</code>", esc(&text(i + 1, i + 1 + j))));
                i += j + 2;
                continue;
            }
        }
        if (rest_starts("**") || rest_starts("__")) && open_ok(2) {
            let m = [c[i], c[i]];
            if let Some(j) = closing(&c, i + 2, &m) {
                out.push_str(&format!("<b>{}</b>", inline(&text(i + 2, j))));
                i = j + 2;
                continue;
            }
        }
        if c[i] == '*' && open_ok(1) && (i == 0 || !c[i - 1].is_alphanumeric()) {
            if let Some(j) = closing(&c, i + 1, &['*']) {
                out.push_str(&format!("<i>{}</i>", inline(&text(i + 1, j))));
                i = j + 1;
                continue;
            }
        }
        if c[i] == '[' {
            if let Some(j) = c[i..].iter().position(|&x| x == ']').map(|j| i + j) {
                if c.get(j + 1) == Some(&'(') {
                    if let Some(k) = c[j..].iter().position(|&x| x == ')').map(|k| j + k) {
                        let url = text(j + 2, k);
                        if url.starts_with("http://") || url.starts_with("https://") {
                            out.push_str(&format!(
                                "<a href=\"{}\">{}</a>",
                                esc(&url).replace('"', "&quot;"),
                                inline(&text(i + 1, j))
                            ));
                            i = k + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push_str(&esc(&c[i].to_string()));
        i += 1;
    }
    out
}

/// Turn a model's markdown answer into Telegram HTML (parse_mode "HTML").
pub fn html(md: &str) -> String {
    let mut out = Vec::new();
    let mut code: Option<Vec<String>> = None;
    for line in md.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(block) => out.push(format!("<pre>{}</pre>", esc(&block.join("\n")))),
                None => code = Some(vec![]),
            }
            continue;
        }
        if let Some(block) = code.as_mut() {
            block.push(line.to_string());
            continue;
        }
        let t = line.trim_start();
        let heading = t.trim_start_matches('#');
        if t.starts_with('#') && heading.starts_with(' ') {
            out.push(format!("<b>{}</b>", inline(heading.trim())));
        } else if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            out.push(format!("• {}", inline(item)));
        } else {
            out.push(inline(line));
        }
    }
    if let Some(block) = code {
        out.push(format!("<pre>{}</pre>", esc(&block.join("\n"))));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::html;

    #[test]
    fn markdown_becomes_telegram_html() {
        assert_eq!(
            html("I'm **Codex**, built on **GPT-6**."),
            "I'm <b>Codex</b>, built on <b>GPT-6</b>."
        );
        assert_eq!(html("an *idea* and `x<y`"), "an <i>idea</i> and <code>x&lt;y</code>");
        assert_eq!(html("2 * 3 * 4 and a_b_c"), "2 * 3 * 4 and a_b_c");
        assert_eq!(html("## Plan\n- one\n* two"), "<b>Plan</b>\n• one\n• two");
        assert_eq!(html("```\nfn a<T>() {}\n```"), "<pre>fn a&lt;T&gt;() {}</pre>");
        assert_eq!(
            html("[site](https://x.io/a?b=1&c=2)"),
            "<a href=\"https://x.io/a?b=1&amp;c=2\">site</a>"
        );
        assert_eq!(html("[bad](javascript:x)"), "[bad](javascript:x)");
        assert_eq!(html("**unclosed"), "**unclosed");
    }
}
