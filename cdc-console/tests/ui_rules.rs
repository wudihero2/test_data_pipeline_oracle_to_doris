//! The page rules from AGENTS.md ("cdc-console page design"), checked on every `cargo test`.
//! They read templates/*.html and static/app.js as text, so a page that breaks one fails here
//! before anyone sees it. scripts/e2e_ui.js checks the same rules in a real browser.

use std::{fs, path::PathBuf};

/// pages of the sidebar menu: links to them navigate; any other page opens in a dialog
const NAV_PAGES: &[&str] = &["/", "/requests", "/audit", "/account"];
/// links that leave the page on purpose (a download, the SSO sign-in)
const NOT_PAGES: &[&str] = &["/export", "/login/sso"];
/// templates of sidebar pages (their POST forms must show the result in a dialog)
const NAV_TEMPLATES: &[&str] = &["list.html", "requests.html", "audit.html", "account.html"];
/// templates that are not pages with a tour (layout, fragments, sign-in, error)
const NO_TOUR: &[&str] = &["base.html", "_table.html", "oracle_meta.html", "login.html", "error.html"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn templates() -> Vec<(String, String)> {
    let mut v: Vec<_> = fs::read_dir(root().join("templates"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "html"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), fs::read_to_string(&p).unwrap()))
        .collect();
    v.sort();
    assert!(v.len() > 5, "templates not found");
    v
}

/// every `<name ...>` start tag, with its line number; `>` inside {{ }} / {% %} does not end it
fn tags<'a>(src: &'a str, name: &str) -> Vec<(usize, &'a str)> {
    let open = format!("<{name}");
    let mut out = Vec::new();
    let b = src.as_bytes();
    let mut i = 0;
    while let Some(off) = src[i..].find(&open) {
        let s = i + off;
        let after = b.get(s + open.len()).copied().unwrap_or(b'>');
        if !(after == b' ' || after == b'\n' || after == b'>') {
            i = s + open.len();
            continue;
        }
        let (mut j, mut depth) = (s, 0);
        while j < b.len() {
            if b[j] == b'{' && matches!(b.get(j + 1), Some(b'{') | Some(b'%')) {
                depth += 1;
                j += 2;
                continue;
            }
            if matches!(b[j], b'}' | b'%') && b.get(j + 1) == Some(&b'}') && depth > 0 {
                depth -= 1;
                j += 2;
                continue;
            }
            if b[j] == b'>' && depth == 0 {
                break;
            }
            j += 1;
        }
        out.push((src[..s].matches('\n').count() + 1, &src[s..=j.min(b.len() - 1)]));
        i = j + 1;
    }
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let s = tag.find(&key)? + key.len();
    Some(&tag[s..s + tag[s..].find('"')?])
}

/// the link is the content of an `<li class="breadcrumb-item ...">`
fn in_breadcrumb(src: &str, tag: &str) -> bool {
    let before = &src[..src.find(tag).unwrap()];
    before.rfind("<li class=\"breadcrumb-item").is_some_and(|i| !before[i..].contains("</li>") && before.ends_with('>'))
}

fn has(tag: &str, name: &str) -> bool {
    tag.contains(&format!(" {name}")) && (tag.contains(&format!(" {name} ")) || tag.contains(&format!(" {name}>")) || tag.contains(&format!(" {name}=")))
}

/// "/table/history?name={{ x }}" -> "/table/history"
fn href_path(href: &str) -> &str {
    href.split(['?', '#']).next().unwrap_or("")
}

fn fail(errors: Vec<String>, rule: &str) {
    assert!(errors.is_empty(), "\n{rule}\n  {}\n", errors.join("\n  "));
}

#[test]
fn no_browser_popups() {
    let js = fs::read_to_string(root().join("static/app.js")).unwrap();
    let mut errors = Vec::new();
    for (n, line) in js.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        for f in ["confirm(", "alert(", "prompt("] {
            let hit = code.match_indices(f).any(|(i, _)| i == 0 || !code.as_bytes()[i - 1].is_ascii_alphanumeric() && code.as_bytes()[i - 1] != b'_');
            if hit {
                errors.push(format!("static/app.js:{}: {}", n + 1, line.trim()));
            }
        }
    }
    for (file, src) in templates() {
        for (n, line) in src.lines().enumerate() {
            if line.contains(" onclick=") || line.contains(" onsubmit=") || line.contains("<script>") {
                errors.push(format!("templates/{file}:{}: inline script", n + 1));
            }
        }
    }
    fail(errors, "Use our own dialog (data-confirm on a form, data-confirm-click on a button), never confirm() / alert() / prompt().");
}

#[test]
fn actions_are_buttons_not_text_links() {
    let mut errors = Vec::new();
    for (file, src) in templates() {
        for (line, tag) in tags(&src, "a") {
            let class = attr(tag, "class").unwrap_or("");
            let href = attr(tag, "href").unwrap_or("");
            let standard = ["btn", "cc-nav-link", "nav-link", "page-link", "cc-chip", "cc-chips-clear"]
                .iter()
                .any(|c| class.split_whitespace().any(|w| w == *c || w.starts_with("btn-") || w.starts_with(&format!("{c}{{"))))
                || href.starts_with("/lang/")
                || in_breadcrumb(&src, tag)
                || (file == "_table.html" && attr(tag, "title") == Some("{{ t.sort_hint }}"));
            if !standard {
                errors.push(format!("templates/{file}:{line}: {tag}"));
            }
        }
    }
    fail(errors, "Every action is a visible button (class=\"btn ...\"). Plain text must not be clickable; only the sidebar, breadcrumbs, tabs, pager, sort headers, filter chips and the language switch are links.");
}

#[test]
fn sub_pages_open_in_a_dialog() {
    let mut errors = Vec::new();
    for (file, src) in templates() {
        for (line, tag) in tags(&src, "a") {
            let class = attr(tag, "class").unwrap_or("");
            if !class.split_whitespace().any(|w| w == "btn") {
                continue;
            }
            let href = attr(tag, "href").unwrap_or("");
            if href.starts_with("{{") {
                continue; // a URL the server builds for this same page (filters, pager)
            }
            let p = href_path(href);
            let page = !NAV_PAGES.contains(&p) && !NOT_PAGES.contains(&p);
            if page && !has(tag, "data-modal") {
                errors.push(format!("templates/{file}:{line}: {href} opens a page; add data-modal"));
            }
            if !page && has(tag, "data-modal") {
                errors.push(format!("templates/{file}:{line}: {href} is a sidebar page or a download; drop data-modal"));
            }
        }
        if NAV_TEMPLATES.contains(&file.as_str()) {
            for (line, tag) in tags(&src, "form") {
                if attr(tag, "method") == Some("post") && !has(tag, "data-modal") {
                    errors.push(format!("templates/{file}:{line}: POST form on a sidebar page; add data-modal so its result shows in a dialog"));
                }
            }
        }
    }
    fail(errors, "A button that does not go to another sidebar page opens in a dialog (data-modal).");
}

#[test]
fn no_hidden_menus() {
    let mut errors = Vec::new();
    for (file, src) in templates() {
        for (n, line) in src.lines().enumerate() {
            if line.contains("dropdown-item") || line.contains('⋯') || line.contains(">…<") || line.contains(">...<") {
                errors.push(format!("templates/{file}:{}: {}", n + 1, line.trim()));
            }
        }
    }
    fail(errors, "Do not hide actions in \"⋯\" menus: put a button in the row or the toolbar.");
}

#[test]
fn few_words_on_the_page() {
    let mut errors = Vec::new();
    for (file, src) in templates() {
        for (n, line) in src.lines().enumerate() {
            let words = ["alert-info", "cc-lead", "<footer", "_intro }}", "_lead }}"];
            if words.iter().any(|w| line.contains(w)) {
                errors.push(format!("templates/{file}:{}: {}", n + 1, line.trim()));
            }
        }
        for (line, tag) in tags(&src, "p") {
            let rest = &src[src.find(tag).unwrap() + tag.len()..];
            let body = rest.split("</p>").next().unwrap_or("").trim();
            if ["_help }}", "_note }}", "_hint }}"].iter().any(|k| body.starts_with("{{ t.") && body.ends_with(k)) {
                errors.push(format!("templates/{file}:{line}: explanation paragraph {body}; put it in the page tour"));
            }
        }
    }
    fail(errors, "Few words: no intro paragraphs, banners or footers. Explanations go into the page tour (data-tour-text).");
}

#[test]
fn every_page_has_a_tour() {
    let mut errors = Vec::new();
    for (file, src) in templates() {
        let steps = src.matches(" data-tour=\"").count();
        if !NO_TOUR.contains(&file.as_str()) && steps == 0 {
            errors.push(format!("templates/{file}: no data-tour steps"));
        }
        for (n, line) in src.lines().enumerate() {
            for (i, _) in line.match_indices(" data-tour=\"") {
                let rest = &line[i..];
                let end = rest.find('>').unwrap_or(rest.len());
                if !rest[..end].contains("data-tour-text=\"{{ t.tour_") {
                    errors.push(format!("templates/{file}:{}: data-tour without data-tour-text=\"{{{{ t.tour_... }}}}\"", n + 1));
                }
            }
        }
    }
    fail(errors, "Every page explains itself in its tour: buttons and sections carry data-tour + data-tour-text (texts in src/i18n.rs).");
}

#[test]
fn the_checks_catch_what_they_should() {
    // the tag scanner copes with > inside template tags
    let t = tags(r#"<a class="btn" href="/x?{% if a > b %}1{% endif %}" data-modal>go</a>"#, "a");
    assert_eq!(t.len(), 1);
    assert!(has(t[0].1, "data-modal"));
    assert_eq!(href_path(attr(t[0].1, "href").unwrap()), "/x");
    assert!(!has(r#"<a class="btn" data-modals>"#, "data-modal"));
}
