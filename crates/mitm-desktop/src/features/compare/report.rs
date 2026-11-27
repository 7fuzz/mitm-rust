use similar::ChangeTag;
use mitm_core::utils::json;
use crate::util::copy::Exchange;
use crate::widgets::diff::{diff_lines, DiffLine};

pub struct Section {
    pub title: &'static str,
    pub lines: Vec<DiffLine>,
    pub added: usize,
    pub removed: usize,
}

impl Section {
    pub fn is_identical(&self) -> bool {
        self.added == 0 && self.removed == 0
    }
}

pub fn compare(a: &Exchange, b: &Exchange) -> Vec<Section> {
    let sections = [
        ("Request", request_line(a), request_line(b)),
        ("Request headers", headers_text(&a.request_headers), headers_text(&b.request_headers)),
        ("Request body", body_text(&a.request_body), body_text(&b.request_body)),
        ("Response status", status_text(a), status_text(b)),
        ("Response headers", headers_text(&a.response_headers), headers_text(&b.response_headers)),
        ("Response body", body_text(&a.response_body), body_text(&b.response_body)),
    ];
    sections.into_iter().map(|(title, before, after)| section(title, &before, &after)).collect()
}

fn section(title: &'static str, before: &str, after: &str) -> Section {
    let lines = diff_lines(before, after);
    let count = |tag| lines.iter().filter(|line| line.tag == tag).count();
    Section { title, added: count(ChangeTag::Insert), removed: count(ChangeTag::Delete), lines }
}

fn request_line(exchange: &Exchange) -> String {
    format!("{} {}", exchange.method, exchange.url)
}

fn status_text(exchange: &Exchange) -> String {
    match exchange.status_code {
        0 => "no response".to_string(),
        code => code.to_string(),
    }
}

/// Names are case-insensitive and their order carries no meaning, so both are normalised away.
fn headers_text(headers: &[(String, String)]) -> String {
    let mut lines: Vec<String> = headers.iter().map(|(k, v)| format!("{}: {}", k.to_lowercase(), v)).collect();
    lines.sort();
    lines.join("\n")
}

/// JSON compares by content, so key order and indentation don't show up as changes.
fn body_text(body: &str) -> String {
    json::canonicalize(body).unwrap_or_else(|_| body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(headers: &[(&str, &str)], body: &str, status: u16) -> Exchange {
        let mut exchange = Exchange::request_only(
            "POST".to_string(),
            "https://a.test/x".to_string(),
            headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body.to_string(),
        );
        exchange.status_code = status;
        exchange.response_body = body.to_string();
        exchange
    }

    fn find<'a>(sections: &'a [Section], title: &str) -> &'a Section {
        sections.iter().find(|s| s.title == title).unwrap()
    }

    #[test]
    fn header_case_and_order_are_ignored() {
        let a = exchange(&[("Accept", "*/*"), ("X-Id", "1")], "{}", 200);
        let b = exchange(&[("x-id", "1"), ("accept", "*/*")], "{}", 200);
        assert!(compare(&a, &b).iter().all(Section::is_identical));
    }

    #[test]
    fn json_key_order_is_ignored_but_values_are_not() {
        let a = exchange(&[], r#"{"a":1,"b":2}"#, 200);
        let b = exchange(&[], "{\n  \"b\": 2,\n  \"a\": 1\n}", 200);
        assert!(find(&compare(&a, &b), "Response body").is_identical());

        let c = exchange(&[], r#"{"a":1,"b":3}"#, 404);
        let sections = compare(&a, &c);
        let body = find(&sections, "Response body");
        assert_eq!((body.added, body.removed), (1, 1));
        assert!(!find(&sections, "Response status").is_identical());
    }
}
