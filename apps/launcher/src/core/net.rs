// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP access policy: HTTPS only, no credentials sent anywhere except an
//! optional GitHub token to api.github.com.

use std::time::Duration;

#[derive(Clone)]
pub struct Net {
    agent: ureq::Agent,
    /// Tests serve fixtures from 127.0.0.1 over plain HTTP. Never set by the application.
    allow_loopback_http: bool,
}

impl Default for Net {
    fn default() -> Self {
        Self::new(false)
    }
}

impl Net {
    pub fn new(allow_loopback_http: bool) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(60))
            .redirects(0)
            .user_agent(concat!("larpcity-launcher/", env!("CARGO_PKG_VERSION")))
            .build();
        Self {
            agent,
            allow_loopback_http,
        }
    }

    /// Accepts `https://host/...`; plain HTTP only for loopback when tests allow it.
    pub fn check_url(&self, url: &str) -> Result<(), String> {
        if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("The address contains spaces or control characters.".into());
        }
        if let Some(rest) = url.strip_prefix("https://") {
            if rest
                .split('/')
                .next()
                .is_some_and(|h| !h.is_empty() && !h.contains('@'))
            {
                return Ok(());
            }
            return Err(format!("Not a valid address: {url}"));
        }
        if self.allow_loopback_http {
            if let Some(rest) = url.strip_prefix("http://") {
                let host = rest.split('/').next().unwrap_or("");
                if host.starts_with("127.0.0.1:") || host == "127.0.0.1" {
                    return Ok(());
                }
            }
        }
        Err(format!("Only https:// addresses are used, not {url}"))
    }

    /// A GET with the policy applied to the address and to every redirect on the way.
    /// `headers` are extra request headers.
    pub fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<ureq::Response, String> {
        let mut url = url.to_owned();
        for _ in 0..6 {
            self.check_url(&url)?;
            let mut req = self.agent.get(&url);
            for (k, v) in headers {
                req = req.set(k, v);
            }
            if url.starts_with("https://api.github.com/") {
                if let Some(token) = std::env::var("GITHUB_TOKEN")
                    .ok()
                    .filter(|t| !t.trim().is_empty())
                {
                    req = req.set("Authorization", &format!("Bearer {}", token.trim()));
                }
            }
            let resp = req.call().map_err(|e| describe(e, &url))?;
            if !matches!(resp.status(), 301 | 302 | 303 | 307 | 308) {
                return Ok(resp);
            }
            let location = resp
                .header("Location")
                .ok_or_else(|| format!("{} sent a redirect without a target.", host_of(&url)))?;
            url = if location.starts_with('/') {
                let scheme_end = url.find("://").map_or(0, |i| i + 3);
                let host_end = url[scheme_end..]
                    .find('/')
                    .map_or(url.len(), |i| i + scheme_end);
                format!("{}{location}", &url[..host_end])
            } else {
                location.to_owned()
            };
        }
        Err(format!("Too many redirects from {}.", host_of(&url)))
    }

    /// A small text body (release lists, checksum files), capped at `limit` bytes.
    pub fn get_text(&self, url: &str, limit: u64) -> Result<String, String> {
        use std::io::Read;
        let mut body = String::new();
        self.get(url, &[("Accept", "application/json, text/plain, */*")])?
            .into_reader()
            .take(limit + 1)
            .read_to_string(&mut body)
            .map_err(|e| format!("Could not read the answer from {}: {e}", host_of(url)))?;
        if body.len() as u64 > limit {
            return Err(format!(
                "The answer from {} is larger than expected.",
                host_of(url)
            ));
        }
        Ok(body)
    }
}

pub fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
}

fn describe(e: ureq::Error, url: &str) -> String {
    let host = host_of(url);
    match e {
        ureq::Error::Status(451, _) => format!(
            "{host} has blocked this address (HTTP 451). Choose another release source in Settings."
        ),
        ureq::Error::Status(404, _) => format!("{host} has nothing at this address (HTTP 404)."),
        ureq::Error::Status(403 | 429, _) => {
            format!("{host} is limiting requests. Try again in a few minutes.")
        }
        ureq::Error::Status(code, _) => format!("{host} answered HTTP {code}."),
        ureq::Error::Transport(t) => format!("Could not reach {host}: {t}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_is_accepted() {
        let net = Net::new(false);
        assert!(
            net.check_url("https://git.larpcity.xyz/api/v1/repos/larpcity/larp/releases")
                .is_ok()
        );
        for bad in [
            "http://git.larpcity.xyz/x",
            "http://127.0.0.1:8000/x",
            "file:///C:/Windows/win.ini",
            "ftp://host/x",
            "https://",
            "https://user:pw@host/x",
            "https://host/a b",
            "https://host/a\nb",
            "javascript:alert(1)",
        ] {
            assert!(net.check_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn tests_may_use_loopback_http_only() {
        let net = Net::new(true);
        assert!(net.check_url("http://127.0.0.1:8123/releases").is_ok());
        assert!(net.check_url("http://127.0.0.1.evil.example/x").is_err());
        assert!(net.check_url("http://localhost.evil.example/x").is_err());
        assert!(net.check_url("http://192.168.0.5/x").is_err());
    }
}
