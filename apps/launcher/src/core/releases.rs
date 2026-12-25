// SPDX-License-Identifier: GPL-3.0-or-later
//! Release sources (GitHub and Gitea/Forgejo APIs), checksum files and choosing
//! the build that fits this PC. The asset-name filter follows Hi_Voltag3's launcher.

use super::Os;
use super::gpu::Vendor;
use super::net::Net;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// A repository that publishes LARP releases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// `https://host/owner/repo`, as shown to the user.
    pub url: String,
    api_base: String,
    github: bool,
}

impl Source {
    /// Accepts `https://host/owner/repo` (with or without `.git` or `/releases`).
    /// Anything that is not HTTPS is refused.
    pub fn parse(text: &str, net: &Net) -> Result<Source, String> {
        let text = text.trim().trim_end_matches('/');
        net.check_url(text)?;
        let (scheme, rest) = text.split_once("://").ok_or("Not an address.")?;
        let (host, path) = rest.split_once('/').ok_or_else(|| {
            format!("{text} names no repository (https://host/owner/repository).")
        })?;
        let path = path.trim_end_matches("/releases").trim_end_matches(".git");
        let parts: Vec<&str> = path.split('/').collect();
        let ok = parts.len() == 2
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
            });
        if !ok {
            return Err(format!(
                "{text} names no repository (https://host/owner/repository)."
            ));
        }
        let github = host.eq_ignore_ascii_case("github.com");
        let api_base = if github {
            format!("https://api.github.com/repos/{path}")
        } else {
            format!("{scheme}://{host}/api/v1/repos/{path}")
        };
        Ok(Source {
            url: format!("{scheme}://{host}/{path}"),
            api_base,
            github,
        })
    }

    pub fn releases_url(&self) -> String {
        if self.github {
            format!("{}/releases?per_page=30", self.api_base)
        } else {
            format!("{}/releases?limit=30", self.api_base)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lower-case hex, when the release list itself carries it (GitHub's `digest`).
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub tag: String,
    pub name: String,
    pub prerelease: bool,
    pub published: String,
    pub notes: String,
    pub page_url: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Flavor {
    Nvidia,
    Amd,
    Arc,
    Linux,
}

impl Flavor {
    pub fn label(self) -> &'static str {
        match self {
            Flavor::Nvidia => "Windows, NVIDIA",
            Flavor::Amd => "Windows, AMD",
            Flavor::Arc => "Windows, Intel Arc",
            Flavor::Linux => "Linux",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// The whole package.
    Full,
    /// The smaller package that goes over an existing folder.
    Update,
}

/// What a release file is, from its name: `larp-<ver>-windows-FULL.zip` is the NVIDIA
/// build (unlabelled), `-windows-amd-`, `-windows-arc-` and `-linux-` name the others.
pub fn classify_asset(name: &str) -> Option<(Flavor, Kind)> {
    let n = name.to_ascii_lowercase();
    let kind = if n.ends_with("-full.zip") {
        Kind::Full
    } else if n.ends_with("-update.zip") {
        Kind::Update
    } else {
        return None;
    };
    let flavor = if n.contains("-linux-") {
        Flavor::Linux
    } else if n.contains("-windows-amd-") {
        Flavor::Amd
    } else if n.contains("-windows-arc-") {
        Flavor::Arc
    } else if n.contains("-windows-") {
        Flavor::Nvidia
    } else {
        return None;
    };
    Some((flavor, kind))
}

/// The builds to offer on this PC, best first. On Windows a known card sees only its
/// own build (an Arc card sees only the Arc build); an unknown card sees every Windows
/// build with the unlabelled one first. Linux has one build for every card.
pub fn flavors_for(os: Os, vendor: Vendor) -> Vec<Flavor> {
    match (os, vendor) {
        (Os::Linux, _) => vec![Flavor::Linux],
        (Os::Windows, Vendor::Nvidia) => vec![Flavor::Nvidia],
        (Os::Windows, Vendor::Amd) => vec![Flavor::Amd],
        (Os::Windows, Vendor::Intel) => vec![Flavor::Arc],
        (Os::Windows, Vendor::Unknown) => vec![Flavor::Nvidia, Flavor::Amd, Flavor::Arc],
    }
}

impl Release {
    pub fn asset(&self, flavor: Flavor, kind: Kind) -> Option<&Asset> {
        self.assets
            .iter()
            .find(|a| classify_asset(&a.name) == Some((flavor, kind)))
    }
    pub fn has_flavor(&self, flavor: Flavor) -> bool {
        self.asset(flavor, Kind::Full).is_some()
    }
    /// The checksum list of the release: `SHA256SUMS.txt` (LARP) or `sha256.txt`.
    pub fn sums_asset(&self) -> Option<&Asset> {
        ["sha256sums.txt", "sha256sums", "sha256.txt"]
            .iter()
            .find_map(|want| {
                self.assets
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(want))
            })
    }
    fn sidecar(&self, asset: &Asset) -> Option<&Asset> {
        let want = format!("{}.sha256", asset.name);
        self.assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(&want))
    }
}

/// Releases that have a build for one of `flavors`, newest first.
pub fn offered<'a>(
    releases: &'a [Release],
    flavors: &[Flavor],
    prereleases: bool,
) -> Vec<&'a Release> {
    releases
        .iter()
        .filter(|r| (prereleases || !r.prerelease) && flavors.iter().any(|f| r.has_flavor(*f)))
        .collect()
}

/// The order of LARP's version names: the numbers, then the release candidate (a
/// finished version is above all of its candidates). `v1.4-rc.3`, `v1.4-amd-rc.3` and
/// `v1.3.1-linux` are such names; any other gives `None`, so a build of someone's own
/// is never called old.
fn rank(tag: &str) -> Option<([u64; 3], u64)> {
    let mut parts = tag.trim().strip_prefix('v')?.split('-');
    let mut numbers = [0; 3];
    for (i, n) in parts.next()?.split('.').enumerate() {
        *numbers.get_mut(i)? = n.parse().ok()?;
    }
    let mut candidate = u64::MAX;
    for part in parts {
        match part.strip_prefix("rc.") {
            Some(n) => candidate = n.parse().ok()?,
            None if matches!(part, "windows" | "amd" | "arc" | "linux") => {}
            None => return None,
        }
    }
    Some((numbers, candidate))
}

/// The build a `BUILD.txt` line names: `LarpCity v1.4-rc.3 - Windows Intel Arc (FULL)`.
pub fn flavor_of(build_line: &str) -> Option<Flavor> {
    let (_, what) = build_line.split_once(" - ")?;
    [
        ("Windows NVIDIA", Flavor::Nvidia),
        ("Windows AMD", Flavor::Amd),
        ("Windows Intel Arc", Flavor::Arc),
        ("Linux", Flavor::Linux),
    ]
    .into_iter()
    .find_map(|(name, flavor)| what.starts_with(name).then_some(flavor))
}

/// The newest release that is newer than `installed` and has a build of the same line.
pub fn newer<'a>(
    releases: &'a [Release],
    installed: &str,
    flavor: Flavor,
    prereleases: bool,
) -> Option<&'a Release> {
    let have = rank(installed)?;
    offered(releases, &[flavor], prereleases)
        .into_iter()
        .filter_map(|r| {
            rank(&r.tag)
                .filter(|rank| *rank > have)
                .map(|rank| (rank, r))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, r)| r)
}

/// Parses the JSON release list of GitHub or Gitea/Forgejo. Drafts are left out; asset
/// addresses that are not acceptable to `net` are dropped.
pub fn parse_releases(json: &str, net: &Net) -> Result<Vec<Release>, String> {
    let data: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| format!("The release list is not valid JSON ({e})."))?;
    let list = data
        .as_array()
        .ok_or("The release list has an unexpected shape.")?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_owned();
    let mut out: Vec<Release> = list
        .iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(false))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?.to_owned();
            let assets = r["assets"]
                .as_array()
                .map(|a| a.as_slice())
                .unwrap_or(&[])
                .iter()
                .filter_map(|a| {
                    let name = a["name"].as_str()?;
                    let url = a["browser_download_url"].as_str()?;
                    let safe_name = !name.is_empty()
                        && !name.contains(['/', '\\', ':'])
                        && name != "."
                        && name != "..";
                    (safe_name && net.check_url(url).is_ok()).then(|| Asset {
                        name: name.to_owned(),
                        url: url.to_owned(),
                        size: a["size"].as_u64().unwrap_or(0),
                        sha256: a["digest"]
                            .as_str()
                            .and_then(|d| d.strip_prefix("sha256:"))
                            .and_then(valid_sha256),
                    })
                })
                .collect();
            let page_url = text(&r["html_url"]);
            Some(Release {
                name: r["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&tag)
                    .to_owned(),
                prerelease: r["prerelease"].as_bool().unwrap_or(false),
                published: r["published_at"]
                    .as_str()
                    .or(r["created_at"].as_str())
                    .unwrap_or("")
                    .to_owned(),
                notes: text(&r["body"]),
                page_url: if net.check_url(&page_url).is_ok() {
                    page_url
                } else {
                    String::new()
                },
                assets,
                tag,
            })
        })
        .collect();
    out.sort_by(|a, b| b.published.cmp(&a.published));
    Ok(out)
}

fn valid_sha256(s: &str) -> Option<String> {
    let s = s.trim();
    (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

/// Parses a checksum list: `<hex>  <name>`, `<hex> *<name>` or `SHA256 (<name>) = <hex>`
/// lines. Keys are lower-cased file names without any folder part.
pub fn parse_sums(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        let pair = if let Some(rest) = line.strip_prefix("SHA256 (") {
            rest.split_once(") = ").map(|(name, hash)| (hash, name))
        } else {
            line.split_once(char::is_whitespace)
                .map(|(hash, name)| (hash, name.trim().trim_start_matches('*')))
        };
        if let Some((hash, name)) = pair {
            if let Some(hash) = valid_sha256(hash) {
                let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
                out.insert(base.to_ascii_lowercase(), hash);
            }
        }
    }
    out
}

/// The SHA-256 an asset must have. There is no "install anyway": a release file
/// without a published checksum is refused.
pub fn expected_sha256(release: &Release, asset: &Asset, net: &Net) -> Result<String, String> {
    if let Some(hash) = &asset.sha256 {
        return Ok(hash.clone());
    }
    let missing = || {
        format!(
            "{} has no published SHA-256 checksum, so it will not be installed.",
            asset.name
        )
    };
    if let Some(sums) = release.sums_asset() {
        let text = net.get_text(&sums.url, 1 << 20)?;
        return parse_sums(&text)
            .remove(&asset.name.to_ascii_lowercase())
            .ok_or_else(missing);
    }
    if let Some(side) = release.sidecar(asset) {
        let text = net.get_text(&side.url, 4096)?;
        return text
            .split_whitespace()
            .find_map(valid_sha256)
            .ok_or_else(missing);
    }
    Err(missing())
}

/// The release list as last fetched, kept so the launcher starts without the network
/// and asks the server only "anything new?" (the mirror's bandwidth is scarce).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseCache {
    pub source: String,
    pub etag: String,
    pub last_modified: String,
    pub fetched_unix: u64,
    pub releases: Vec<Release>,
}

/// How long a cached list is used without asking the server at all.
pub const CACHE_FRESH_SECS: u64 = 30 * 60;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Freshness {
    /// Used as cached, no request made.
    Cached,
    /// The server said nothing changed (HTTP 304).
    NotModified,
    /// A new list was downloaded.
    Fetched,
    /// The server could not be reached; the cached list is shown.
    Stale,
}

/// Loads the release list of the first source that works. `force` skips the freshness
/// window but still sends a conditional request.
pub fn load_releases(
    sources: &[String],
    cache_file: &Path,
    net: &Net,
    now: u64,
    force: bool,
) -> Result<(ReleaseCache, Freshness), String> {
    let mut cache: ReleaseCache = super::config::read_json(cache_file).unwrap_or_default();
    let mut errors = Vec::new();
    for text in sources {
        let source = match Source::parse(text, net) {
            Ok(s) => s,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let cached = cache.source == source.url && !cache.releases.is_empty();
        if cached && !force && now.saturating_sub(cache.fetched_unix) < CACHE_FRESH_SECS {
            return Ok((cache, Freshness::Cached));
        }
        let mut headers = vec![("Accept", "application/json")];
        if cached && !cache.etag.is_empty() {
            headers.push(("If-None-Match", cache.etag.as_str()));
        }
        if cached && !cache.last_modified.is_empty() {
            headers.push(("If-Modified-Since", cache.last_modified.as_str()));
        }
        match net.get(&source.releases_url(), &headers) {
            Ok(resp) if resp.status() == 304 && cached => {
                cache.fetched_unix = now;
                let _ = super::config::write_json(cache_file, &cache);
                return Ok((cache, Freshness::NotModified));
            }
            Ok(resp) => {
                let etag = resp.header("ETag").unwrap_or("").to_owned();
                let last_modified = resp.header("Last-Modified").unwrap_or("").to_owned();
                let mut body = String::new();
                use std::io::Read;
                let read = resp
                    .into_reader()
                    .take(8 << 20)
                    .read_to_string(&mut body)
                    .map_err(|e| e.to_string());
                match read.and_then(|_| parse_releases(&body, net)) {
                    Ok(releases) => {
                        cache = ReleaseCache {
                            source: source.url.clone(),
                            etag,
                            last_modified,
                            fetched_unix: now,
                            releases,
                        };
                        let _ = super::config::write_json(cache_file, &cache);
                        return Ok((cache, Freshness::Fetched));
                    }
                    Err(e) => errors.push(format!("{}: {e}", source.url)),
                }
            }
            Err(e) => {
                errors.push(e);
                if cached {
                    return Ok((cache, Freshness::Stale));
                }
            }
        }
    }
    if !cache.releases.is_empty() {
        return Ok((cache, Freshness::Stale));
    }
    Err(if errors.is_empty() {
        "No release source is configured.".into()
    } else {
        errors.join("\n")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shape of the Forgejo answer for a LARP release (names and sizes as published).
    pub(crate) const FORGEJO: &str = r#"[
      {"tag_name":"v1.4-rc.2","name":"","prerelease":true,"draft":false,"published_at":"2026-12-16T22:00:53Z","body":"notes",
       "html_url":"https://git.larpcity.xyz/larpcity/larp/releases/tag/v1.4-rc.2","assets":[
        {"name":"SHA256SUMS.txt","size":832,"browser_download_url":"https://git.larpcity.xyz/larpcity/larp/releases/download/v1.4-rc.2/SHA256SUMS.txt"},
        {"name":"larp-v1.4-amd-rc.2-windows-amd-FULL.zip","size":140268208,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.4-amd-rc.2-windows-amd-FULL.zip"},
        {"name":"larp-v1.4-amd-rc.2-windows-amd-UPDATE.zip","size":135434388,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.4-amd-rc.2-windows-amd-UPDATE.zip"},
        {"name":"larp-v1.4-arc-rc.2-windows-arc-FULL.zip","size":140267326,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.4-arc-rc.2-windows-arc-FULL.zip"},
        {"name":"larp-v1.4-linux-rc.2-linux-FULL.zip","size":140329835,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.4-linux-rc.2-linux-FULL.zip"},
        {"name":"larp-v1.4-rc.2-windows-FULL.zip","size":141559351,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.4-rc.2-windows-FULL.zip"},
        {"name":"larp-v1.4-rc.2-windows-UPDATE.zip","size":136725660,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.4-rc.2-windows-UPDATE.zip"},
        {"name":"evil.zip","size":1,"browser_download_url":"http://plain.example/evil-windows-FULL.zip"},
        {"name":"..\\up-windows-FULL.zip","size":1,"browser_download_url":"https://git.larpcity.xyz/d/x"}]},
      {"tag_name":"v1.3.1","name":"LarpCity v1.3.1","prerelease":false,"draft":false,"published_at":"2026-12-11T19:04:15Z","body":"",
       "html_url":"javascript:alert(1)","assets":[
        {"name":"larp-v1.3.1-windows-FULL.zip","size":133940605,"browser_download_url":"https://git.larpcity.xyz/d/larp-v1.3.1-windows-FULL.zip",
         "digest":"sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}]},
      {"tag_name":"v1.3.1-arc-rc.4","prerelease":true,"draft":false,"published_at":"2026-12-10T17:34:49Z","assets":[
        {"name":"larp-v1.3.1-arc-rc.4-windows-arc-FULL.zip","size":135174557,"browser_download_url":"https://git.larpcity.xyz/d/a.zip"}]},
      {"tag_name":"v9-draft","draft":true,"published_at":"2027-01-01T00:00:00Z","assets":[]}
    ]"#;

    fn parsed() -> Vec<Release> {
        parse_releases(FORGEJO, &Net::new(false)).unwrap()
    }

    #[test]
    fn sources_must_be_https_repositories() {
        let net = Net::new(false);
        let s = Source::parse("https://git.larpcity.xyz/larpcity/larp/", &net).unwrap();
        assert_eq!(s.url, "https://git.larpcity.xyz/larpcity/larp");
        assert_eq!(
            s.releases_url(),
            "https://git.larpcity.xyz/api/v1/repos/larpcity/larp/releases?limit=30"
        );
        let g = Source::parse("https://github.com/owner/repo.git", &net).unwrap();
        assert_eq!(
            g.releases_url(),
            "https://api.github.com/repos/owner/repo/releases?per_page=30"
        );
        for bad in [
            "http://git.larpcity.xyz/larpcity/larp",
            "owner/repo",
            "https://host/only",
            "https://host/a/b/c",
            "https://host/a/b?x=1",
            "",
        ] {
            assert!(Source::parse(bad, &net).is_err(), "{bad}");
        }
    }

    #[test]
    fn classifies_release_files_by_name() {
        use Flavor::*;
        use Kind::*;
        for (name, want) in [
            ("larp-v1.4-rc.2-windows-FULL.zip", Some((Nvidia, Full))),
            ("larp-v1.4-rc.2-windows-UPDATE.zip", Some((Nvidia, Update))),
            ("larp-v1.4-amd-rc.2-windows-amd-FULL.zip", Some((Amd, Full))),
            (
                "larp-v1.4-arc-rc.2-windows-arc-UPDATE.zip",
                Some((Arc, Update)),
            ),
            ("larp-v1.3.1-linux-linux-FULL.zip", Some((Linux, Full))),
            ("SHA256SUMS.txt", None),
            ("larp-v1.4-source.zip", None),
            ("notes-windows-FULL.zip.sha256", None),
        ] {
            assert_eq!(classify_asset(name), want, "{name}");
        }
    }

    #[test]
    fn parses_the_list_and_drops_drafts_and_unsafe_assets() {
        let r = parsed();
        assert_eq!(
            r.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(),
            ["v1.4-rc.2", "v1.3.1", "v1.3.1-arc-rc.4"]
        );
        assert_eq!(
            r[0].name, "v1.4-rc.2",
            "an empty name falls back to the tag"
        );
        assert!(
            r[0].assets
                .iter()
                .all(|a| a.url.starts_with("https://") && !a.name.contains('\\'))
        );
        assert_eq!(r[0].assets.len(), 7);
        assert_eq!(
            r[1].page_url, "",
            "a page address that is not https is not kept"
        );
        assert_eq!(r[1].assets[0].sha256.as_deref(), Some(&"a".repeat(64)[..]));
    }

    #[test]
    fn each_card_is_offered_only_its_own_build() {
        let r = parsed();
        let tags = |os, vendor, pre| -> Vec<&str> {
            offered(&r, &flavors_for(os, vendor), pre)
                .iter()
                .map(|r| r.tag.as_str())
                .collect()
        };
        assert_eq!(
            tags(Os::Windows, Vendor::Nvidia, true),
            ["v1.4-rc.2", "v1.3.1"]
        );
        assert_eq!(tags(Os::Windows, Vendor::Nvidia, false), ["v1.3.1"]);
        assert_eq!(tags(Os::Windows, Vendor::Amd, true), ["v1.4-rc.2"]);
        assert_eq!(
            tags(Os::Windows, Vendor::Intel, true),
            ["v1.4-rc.2", "v1.3.1-arc-rc.4"]
        );
        assert_eq!(tags(Os::Linux, Vendor::Nvidia, true), ["v1.4-rc.2"]);
        assert_eq!(
            tags(Os::Windows, Vendor::Unknown, true),
            ["v1.4-rc.2", "v1.3.1", "v1.3.1-arc-rc.4"]
        );
        assert_eq!(
            flavors_for(Os::Windows, Vendor::Unknown)[0],
            Flavor::Nvidia,
            "the unlabelled build is offered first"
        );
        let arc = r[0].asset(Flavor::Arc, Kind::Full).unwrap();
        assert_eq!(arc.name, "larp-v1.4-arc-rc.2-windows-arc-FULL.zip");
        assert!(r[0].asset(Flavor::Arc, Kind::Update).is_none());
        assert!(r[0].asset(Flavor::Nvidia, Kind::Update).is_some());
    }

    #[test]
    fn only_a_newer_version_of_the_same_line_is_told_of() {
        let r = parsed();
        let told = |installed, flavor, pre| newer(&r, installed, flavor, pre).map(|r| &r.tag[..]);
        use Flavor::*;
        assert_eq!(told("v1.3.1", Nvidia, true), Some("v1.4-rc.2"));
        assert_eq!(told("v1.4-rc.1", Nvidia, true), Some("v1.4-rc.2"));
        assert_eq!(
            told("v1.4-rc.1", Nvidia, false),
            None,
            "no pre-releases wanted"
        );
        for same_or_newer in ["v1.4-rc.2", "v1.4-rc.10", "v1.4", "v1.10"] {
            assert_eq!(told(same_or_newer, Nvidia, true), None, "{same_or_newer}");
        }
        // The packages for the other cards carry their line in the version's name.
        assert_eq!(told("v1.4-amd-rc.1", Amd, true), Some("v1.4-rc.2"));
        assert_eq!(told("v1.4-amd-rc.2", Amd, true), None);
        // What only the Arc build got is told to the Arc build alone.
        let arc_only = &r[2..];
        let told = |flavor| newer(arc_only, "v1.3", flavor, true).map(|r| &r.tag[..]);
        assert_eq!(told(Arc), Some("v1.3.1-arc-rc.4"));
        assert!([Nvidia, Amd, Linux].into_iter().all(|f| told(f).is_none()));
        // The list is in order of its dates; a later fix of an old version is not newer.
        let mut dated = parsed();
        dated.swap(0, 1);
        assert_eq!(
            newer(&dated, "v1.3", Nvidia, true).unwrap().tag,
            "v1.4-rc.2"
        );
        for own in ["", "nightly", "v1.3-mine", "v1.3-rc.x", "1.3", "v1.2.3.4"] {
            assert_eq!(newer(&r, own, Nvidia, true), None, "{own}");
        }
    }

    #[test]
    fn the_line_is_read_from_the_build_file() {
        for (line, want) in [
            (
                "LarpCity v1.4-rc.3 - Windows NVIDIA (FULL)",
                Some(Flavor::Nvidia),
            ),
            (
                "LarpCity v1.4-amd-rc.3 - Windows AMD (UPDATE)",
                Some(Flavor::Amd),
            ),
            (
                "LarpCity v1.4-arc-rc.3 - Windows Intel Arc (FULL)",
                Some(Flavor::Arc),
            ),
            (
                "LarpCity v1.4-linux-rc.3 - Linux/Proton (FULL)",
                Some(Flavor::Linux),
            ),
            ("LarpCity v1.4-rc.3 - something else", None),
            ("", None),
        ] {
            assert_eq!(flavor_of(line), want, "{line}");
        }
    }

    #[test]
    fn parses_checksum_lists() {
        let h1 = "0123456789abcdef".repeat(4);
        let h2 = "F".repeat(64);
        let text = format!(
            "\u{feff}{h1}  larp-a-windows-FULL.zip\r\n{h2} *dist/Larp-B-linux-FULL.zip\nSHA256 (c.zip) = {h1}\nnot-a-hash  d.zip\n\n# comment\n"
        );
        let sums = parse_sums(&text);
        assert_eq!(sums.len(), 3);
        assert_eq!(sums["larp-a-windows-full.zip"], h1);
        assert_eq!(sums["larp-b-linux-full.zip"], "f".repeat(64));
        assert_eq!(sums["c.zip"], h1);
    }

    #[test]
    fn a_file_without_a_checksum_is_refused() {
        let net = Net::new(false);
        let r = parsed();
        // v1.3.1 carries a digest in the list itself.
        assert_eq!(
            expected_sha256(&r[1], &r[1].assets[0], &net).unwrap(),
            "a".repeat(64)
        );
        // The arc-rc.4 fixture has neither a digest, a SHA256SUMS.txt nor a sidecar.
        let err = expected_sha256(&r[2], &r[2].assets[0], &net).unwrap_err();
        assert!(err.contains("no published SHA-256"), "{err}");
        assert_eq!(r[0].sums_asset().unwrap().name, "SHA256SUMS.txt");
    }
}
