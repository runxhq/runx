use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;
use runx_contracts::{JsonObject, JsonValue};
use url::Url;

use super::ExtractMode;

pub(super) fn extract_content(
    body: &str,
    mode: ExtractMode,
    base_url: &Url,
    content_type: &str,
) -> Result<JsonValue, String> {
    match mode {
        ExtractMode::Text => Ok(JsonValue::String(extract_text(body)?)),
        ExtractMode::Links => Ok(JsonValue::Array(extract_links(body, base_url)?)),
        ExtractMode::Json => serde_json::from_str::<JsonValue>(body)
            .map_err(|error| format!("the page is not one JSON document: {error}")),
        ExtractMode::Metadata => Ok(JsonValue::Object(JsonObject::from([
            (
                "title".to_owned(),
                optional_json(first_capture(title_regex()?, body)?),
            ),
            (
                "description".to_owned(),
                optional_json(meta_description(body)?),
            ),
            (
                "canonical".to_owned(),
                optional_json(canonical_url(body, base_url)?),
            ),
            (
                "declared_language".to_owned(),
                optional_json(first_capture(language_regex()?, body)?),
            ),
            (
                "content_type".to_owned(),
                JsonValue::String(content_type.to_owned()),
            ),
        ]))),
    }
}

fn extract_text(body: &str) -> Result<String, String> {
    let without_hidden = replace_all(hidden_regex()?, body, " ");
    let without_tags = replace_all(tag_regex()?, &without_hidden, " ");
    let normalized = replace_all(whitespace_regex()?, &without_tags, " ");
    decode_entities(normalized.trim())
}

/// Each link once, in the order the page gives them: its absolute address and
/// its text, which says what it leads to. A link given more than once keeps
/// its fullest text; a link with no text of its own, such as an image, is
/// named by its label.
fn extract_links(body: &str, base_url: &Url) -> Result<Vec<JsonValue>, String> {
    let mut order = Vec::new();
    let mut texts = BTreeMap::<String, String>::new();
    for captures in anchor_regex()?.captures_iter(body) {
        let (Some(attributes), Some(inner)) = (captures.get(1), captures.get(2)) else {
            continue;
        };
        let Some(href) = href_regex()?
            .captures(attributes.as_str())
            .and_then(|found| found.get(1))
        else {
            continue;
        };
        let Ok(url) = base_url.join(&decode_entities(href.as_str())?) else {
            continue;
        };
        let text = link_text(attributes.as_str(), inner.as_str())?;
        let url = url.to_string();
        match texts.get_mut(&url) {
            Some(known) if text.len() > known.len() => *known = text,
            Some(_) => {}
            None => {
                order.push(url.clone());
                texts.insert(url, text);
            }
        }
    }
    Ok(order
        .into_iter()
        .map(|url| {
            let text = texts.remove(&url).unwrap_or_default();
            JsonValue::Object(JsonObject::from([
                ("url".to_owned(), JsonValue::String(url)),
                ("text".to_owned(), JsonValue::String(text)),
            ]))
        })
        .collect())
}

/// A link's text, or the label of a link that has none.
fn link_text(attributes: &str, inner: &str) -> Result<String, String> {
    let text = extract_text(inner)?;
    if !text.is_empty() {
        return Ok(text);
    }
    let label = label_regex()?
        .captures(attributes)
        .or(label_regex()?.captures(inner))
        .and_then(|found| found.get(1))
        .map(|found| found.as_str().trim().to_owned())
        .unwrap_or_default();
    decode_entities(&label)
}

fn meta_description(body: &str) -> Result<Option<String>, String> {
    let first = first_capture(meta_name_first_regex()?, body)?;
    if first.is_some() {
        Ok(first)
    } else {
        first_capture(meta_content_first_regex()?, body)
    }
}

fn canonical_url(body: &str, base_url: &Url) -> Result<Option<String>, String> {
    let Some(value) = first_capture(canonical_regex()?, body)? else {
        return Ok(None);
    };
    Ok(base_url.join(&value).ok().map(|url| url.to_string()))
}

fn first_capture(regex: &Regex, body: &str) -> Result<Option<String>, String> {
    let Some(value) = regex.captures(body).and_then(|captures| captures.get(1)) else {
        return Ok(None);
    };
    let normalized = replace_all(whitespace_regex()?, value.as_str(), " ");
    decode_entities(normalized.trim()).map(Some)
}

fn optional_json(value: Option<String>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::String)
}

fn decode_entities(value: &str) -> Result<String, String> {
    let named = value
        .replace("&nbsp;", " ")
        .replace("&NBSP;", " ")
        .replace("&amp;", "&")
        .replace("&AMP;", "&")
        .replace("&lt;", "<")
        .replace("&LT;", "<")
        .replace("&gt;", ">")
        .replace("&GT;", ">")
        .replace("&quot;", "\"")
        .replace("&QUOT;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");
    Ok(numeric_entity_regex()?
        .replace_all(&named, |captures: &regex::Captures<'_>| {
            let raw = captures.get(1).map_or("", |value| value.as_str());
            let code = raw
                .strip_prefix(['x', 'X'])
                .map_or_else(|| raw.parse::<u32>(), |hex| u32::from_str_radix(hex, 16));
            code.ok()
                .and_then(char::from_u32)
                .map_or_else(|| captures[0].to_owned(), |character| character.to_string())
        })
        .into_owned())
}

fn replace_all(regex: &Regex, value: &str, replacement: &str) -> String {
    regex.replace_all(value, replacement).into_owned()
}

fn cached_regex(
    cell: &'static OnceLock<Result<Regex, String>>,
    pattern: &str,
) -> Result<&'static Regex, String> {
    match cell.get_or_init(|| Regex::new(pattern).map_err(|error| error.to_string())) {
        Ok(regex) => Ok(regex),
        Err(error) => Err(format!("an extraction pattern failed to compile: {error}")),
    }
}

fn title_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r"(?is)<title[^>]*>(.*?)</title>")
}

fn language_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r#"(?is)<html[^>]*\blang=["']([^"']+)["']"#)
}

fn meta_name_first_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(
        &VALUE,
        r#"(?is)<meta[^>]+name=["']description["'][^>]+content=["']([^"']*)["']"#,
    )
}

fn meta_content_first_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(
        &VALUE,
        r#"(?is)<meta[^>]+content=["']([^"']*)["'][^>]+name=["']description["']"#,
    )
}

fn canonical_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(
        &VALUE,
        r#"(?is)<link[^>]+rel=["'][^"']*canonical[^"']*["'][^>]+href=["']([^"']+)["']"#,
    )
}

fn anchor_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r"(?is)<a\b([^>]*)>(.*?)</a\s*>")
}

fn href_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r#"(?is)\bhref=["']([^"']+)["']"#)
}

fn label_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(
        &VALUE,
        r#"(?is)\b(?:aria-label|title|alt)=["']([^"']+)["']"#,
    )
}

fn hidden_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(
        &VALUE,
        r"(?is)<(?:script|style|noscript)\b[^>]*>.*?</(?:script|style|noscript)>",
    )
}

fn tag_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r"(?s)<[^>]+>")
}

fn whitespace_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r"\s+")
}

fn numeric_entity_regex() -> Result<&'static Regex, String> {
    static VALUE: OnceLock<Result<Regex, String>> = OnceLock::new();
    cached_regex(&VALUE, r"&#([xX][0-9a-fA-F]+|[0-9]+);")
}

#[cfg(test)]
mod tests {
    use super::{extract_links, extract_text};
    use runx_contracts::JsonValue;
    use url::Url;

    #[test]
    fn extraction_is_native_and_resolves_links() -> Result<(), Box<dyn std::error::Error>> {
        let body = r#"<html><body><script>no</script><p>A &amp; B</p><a href="/next">Next</a></body></html>"#;
        assert_eq!(extract_text(body)?, "A & B Next");
        let link = |url: &str, text: &str| {
            JsonValue::Object(runx_contracts::JsonObject::from([
                ("url".to_owned(), JsonValue::String(url.to_owned())),
                ("text".to_owned(), JsonValue::String(text.to_owned())),
            ]))
        };
        assert_eq!(
            extract_links(body, &Url::parse("https://example.com/start")?)?,
            vec![link("https://example.com/next", "Next")]
        );
        // A story linked by its picture and by its headline keeps the headline;
        // a link with no text is named by its label.
        let front = r#"<a href="/s/1"><img src="a.jpg" alt="A photo"></a><h2><a class="t" href="/s/1">Cities that &amp; worked</a></h2><a href="https://x.example/" aria-label="Share"><svg></svg></a>"#;
        assert_eq!(
            extract_links(front, &Url::parse("https://news.example/")?)?,
            vec![
                link("https://news.example/s/1", "Cities that & worked"),
                link("https://x.example/", "Share")
            ]
        );
        Ok(())
    }
}
