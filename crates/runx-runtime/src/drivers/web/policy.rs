use std::collections::BTreeSet;

use url::Url;

/// The hosts a call may reach: `*` for any public host, an exact host, or
/// `*.` and a host for its subdomains. An entry written as an address, or with
/// a path or a port, is read as the host it names.
pub(super) fn normalize_allowlist(values: &[String]) -> Result<Vec<String>, String> {
    let mut unique = BTreeSet::new();
    for value in values {
        // Any public host only when written as that, never by trimming what was.
        if value.trim() == "*" {
            unique.insert("*".to_owned());
            continue;
        }
        let entry = host_of(value.trim())
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if entry.is_empty() {
            return Err("allowlist entries must be non-empty strings".to_owned());
        }
        let host = entry.strip_prefix("*.").unwrap_or(&entry);
        if host.is_empty()
            || host.contains(['/', ':', '*', '?', '#', '@'])
            || host.contains(char::is_whitespace)
            || host.starts_with('.')
            || host.ends_with('.')
        {
            return Err(format!(
                "allowlist entry {value:?} is not a host: name hosts such as \"example.com\" or \"*.example.com\", or leave allowlist out to read any public page"
            ));
        }
        unique.insert(entry);
    }
    Ok(unique.into_iter().collect())
}

/// The host an allowlist entry names: an address's own host, or what comes
/// before a path, query or port.
fn host_of(entry: &str) -> String {
    if entry.contains("://") {
        return Url::parse(entry)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| entry.to_owned());
    }
    let head = entry.split(['/', '?', '#']).next().unwrap_or_default();
    match head.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            host.to_owned()
        }
        _ => head.to_owned(),
    }
}

/// Whether the allowlist admits a host. An exact host also admits its `www.`
/// form, and a `www.` host the bare one: they name one site.
pub(super) fn host_allowed(host: &str, allowlist: &[String]) -> bool {
    let site = |name: &str| name.strip_prefix("www.").unwrap_or(name).to_owned();
    allowlist.iter().any(|entry| {
        entry == "*"
            || entry == host
            || (!entry.starts_with("*.") && site(entry) == site(host))
            || entry.strip_prefix("*.").is_some_and(|suffix| {
                host.len() > suffix.len()
                    && host.ends_with(suffix)
                    && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
            })
    })
}

pub(super) fn parse_web_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|error| format!("invalid URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("url must use http or https".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url must not contain credentials".to_owned());
    }
    if url.host_str().is_none() {
        return Err("url must contain a host".to_owned());
    }
    Ok(url)
}

pub(super) fn normalized_host(url: &Url) -> Option<String> {
    url.host_str()
        .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{host_allowed, normalize_allowlist};

    #[test]
    fn wildcard_allowlist_requires_a_subdomain() {
        let allowlist = vec!["*.example.com".to_owned()];
        assert!(host_allowed("docs.example.com", &allowlist));
        assert!(!host_allowed("example.com", &allowlist));
        assert!(!host_allowed("notexample.com", &allowlist));
    }

    #[test]
    fn global_wildcard_allows_any_public_host_name() {
        let allowlist = normalize_allowlist(&["*".to_owned()]).unwrap();
        assert!(host_allowed("example.com", &allowlist));
        assert!(host_allowed("docs.example.net", &allowlist));
    }

    #[test]
    fn an_exact_host_admits_its_www_form_and_no_other_subdomain() {
        let bare = normalize_allowlist(&["politico.com".to_owned()]).unwrap();
        assert!(host_allowed("politico.com", &bare));
        assert!(host_allowed("www.politico.com", &bare));
        assert!(!host_allowed("news.politico.com", &bare));
        assert!(!host_allowed("notpolitico.com", &bare));
        let www = normalize_allowlist(&["www.hud.gov".to_owned()]).unwrap();
        assert!(host_allowed("hud.gov", &www));
        assert!(!host_allowed("archives.hud.gov", &www));
    }

    #[test]
    fn an_entry_written_as_an_address_is_read_as_its_host() {
        let entries = [
            "https://www.politico.com/news/2026/08/07/story",
            "Example.org/path?query",
            "example.net:443",
            "*.example.edu.",
        ]
        .map(str::to_owned);
        assert_eq!(
            normalize_allowlist(&entries).unwrap(),
            [
                "*.example.edu",
                "example.net",
                "example.org",
                "www.politico.com"
            ]
        );
    }

    #[test]
    fn allowlist_rejects_what_names_no_host() {
        for entry in [
            "exa mple.com",
            "user@example.com",
            "*.",
            ".example.com",
            "https://",
        ] {
            let refused = normalize_allowlist(&[entry.to_owned()]).unwrap_err();
            assert!(
                refused.contains("leave allowlist out"),
                "{entry}: {refused}"
            );
        }
        assert!(normalize_allowlist(&[]).unwrap().is_empty());
    }
}
