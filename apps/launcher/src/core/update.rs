// SPDX-License-Identifier: GPL-3.0-or-later
//! Launcher update check. It only ever tells the player that a newer version
//! exists and where its page is: the launcher never downloads or replaces itself.
//! There is no built-in address; without one in Settings no request is made.

use super::net::Net;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    /// The page to open (https), when the answer has one.
    pub page_url: Option<String>,
    pub notes: String,
}

/// `1.4.0-rc.2` -> ([1, 4, 0], pre-release?). Missing parts count as 0.
pub fn parse_version(v: &str) -> Option<([u64; 3], bool)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match v.split_once(['-', '+']) {
        Some((c, _)) => (c, v.contains('-')),
        None => (v, false),
    };
    let mut parts = [0u64; 3];
    let mut n = 0;
    for p in core.split('.') {
        if n == 3 {
            return None;
        }
        parts[n] = p.parse().ok()?;
        n += 1;
    }
    (n > 0).then_some((parts, pre))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        // With equal numbers, a release is newer than its own pre-release.
        (Some((a, a_pre)), Some((b, b_pre))) => a > b || (a == b && b_pre && !a_pre),
        _ => false,
    }
}

/// Reads `{"version": "...", "url": "...", "notes": "..."}` or one release object of
/// a GitHub/Gitea API (`tag_name`, `html_url`, `body`), or a list of those (first entry).
pub fn parse_answer(json: &str, current: &str) -> Result<Option<UpdateInfo>, String> {
    let data: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| format!("The update answer is not valid JSON ({e})."))?;
    let obj = if data.is_array() { &data[0] } else { &data };
    let s = |a: &str, b: &str| {
        obj[a]
            .as_str()
            .or(obj[b].as_str())
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let version = s("version", "tag_name");
    if version.is_empty() {
        return Err("The update answer names no version.".into());
    }
    if !is_newer(&version, current) {
        return Ok(None);
    }
    let page = s("url", "html_url");
    Ok(Some(UpdateInfo {
        version,
        page_url: super::links::check_web_url(&page).is_ok().then_some(page),
        notes: s("notes", "body").chars().take(2000).collect(),
    }))
}

/// `Ok(None)`: up to date, or no address configured.
pub fn check(net: &Net, url: &str, current: &str) -> Result<Option<UpdateInfo>, String> {
    if url.trim().is_empty() {
        return Ok(None);
    }
    parse_answer(&net.get_text(url.trim(), 1 << 20)?, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("v1.0", "0.9.9"));
        assert!(is_newer("1.4.0", "1.4.0-rc.2"));
        assert!(!is_newer("1.4.0-rc.3", "1.4.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(!is_newer("1.2.3.4", "0.1.0"));
    }

    #[test]
    fn reads_both_answer_shapes_and_never_trusts_the_link() {
        let own = parse_answer(
            r#"{"version":"0.3.0","url":"https://larpcity.xyz/launcher","notes":"Fixes."}"#,
            "0.1.0",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (
                own.version.as_str(),
                own.page_url.as_deref(),
                own.notes.as_str()
            ),
            ("0.3.0", Some("https://larpcity.xyz/launcher"), "Fixes.")
        );
        let api = parse_answer(r#"[{"tag_name":"v0.2.0","html_url":"http://plain.example/x","body":"b"},{"tag_name":"v0.1.0"}]"#, "0.1.0").unwrap().unwrap();
        assert_eq!(api.version, "v0.2.0");
        assert_eq!(api.page_url, None, "a link that is not https is dropped");
        assert_eq!(
            parse_answer(r#"{"version":"0.1.0"}"#, "0.1.0").unwrap(),
            None
        );
        assert!(parse_answer("{}", "0.1.0").is_err());
        assert!(parse_answer("<html>", "0.1.0").is_err());
    }

    #[test]
    fn no_address_means_no_request() {
        assert_eq!(check(&Net::new(false), "  ", "0.1.0").unwrap(), None);
        assert!(check(&Net::new(false), "http://example.org/v.json", "0.1.0").is_err());
    }
}
