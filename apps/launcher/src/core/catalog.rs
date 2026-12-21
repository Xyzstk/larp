// SPDX-License-Identifier: GPL-3.0-or-later
//! The list behind "Browse mods": links to mods made by other people, each to its
//! author's own page. Links only. The launcher downloads, installs and ships none of
//! them, and what a page offers is its author's business, not the launcher's.
//!
//! The list is data (`assets/mods-catalog.json`), built into the program. Nothing in
//! it is fetched, so it cannot change under a player.

use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub author: String,
    /// The author's own page for the mod. `https://`, on one of `Catalog::hosts`.
    pub url: String,
    pub category: String,
    /// As the author states it; "No licence stated" where there is none.
    pub licence: String,
    /// One line on what it does.
    pub about: String,
    /// What else has to be installed for it to run. Empty: nothing.
    pub needs: String,
    /// Something to know before installing it. Empty: nothing.
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Catalog {
    pub about: String,
    /// The only sites an entry may link to.
    pub hosts: Vec<String>,
    /// In the order they are shown.
    pub categories: Vec<String>,
    pub mods: Vec<Entry>,
}

/// The site an `https://` address is on.
fn host(url: &str) -> &str {
    url.strip_prefix("https://")
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
}

impl Catalog {
    pub fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("The mod list could not be read: {e}"))
    }

    /// Everything wrong with the list, in words. Empty when it is sound.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.hosts.is_empty() || self.categories.is_empty() || self.mods.is_empty() {
            out.push("hosts, categories and mods must not be empty".to_owned());
        }
        let mut names = std::collections::HashSet::new();
        let mut urls = std::collections::HashSet::new();
        for m in &self.mods {
            let who = if m.name.is_empty() { &m.url } else { &m.name };
            for (field, value) in [
                ("name", &m.name),
                ("author", &m.author),
                ("url", &m.url),
                ("category", &m.category),
                ("licence", &m.licence),
                ("about", &m.about),
            ] {
                if value.trim().is_empty() {
                    out.push(format!("{who}: no {field}"));
                }
            }
            for (field, value) in [
                ("name", &m.name),
                ("author", &m.author),
                ("licence", &m.licence),
                ("about", &m.about),
                ("needs", &m.needs),
                ("note", &m.note),
            ] {
                if value.contains(['\n', '\r', '\t']) || value != value.trim() {
                    out.push(format!("{who}: {field} is not one clean line"));
                }
            }
            if m.about.chars().count() > 120 {
                out.push(format!(
                    "{who}: about is longer than one line of 120 characters"
                ));
            }
            if let Err(e) = super::links::check_web_url(&m.url) {
                out.push(format!("{who}: {e}"));
            } else if !self.hosts.iter().any(|h| h == host(&m.url)) {
                out.push(format!("{who}: {} is not a listed host", host(&m.url)));
            } else if host(&m.url) == "github.com" {
                // The page of one repository: github.com/<owner>/<repository>, nothing after it.
                let path: Vec<&str> = m.url["https://github.com".len()..]
                    .trim_matches('/')
                    .split('/')
                    .collect();
                if path.len() != 2 || path.iter().any(|part| part.is_empty()) {
                    out.push(format!("{who}: {} is not a repository page", m.url));
                } else if !path[0].eq_ignore_ascii_case(&m.author) {
                    out.push(format!(
                        "{who}: the page is not the author's own ({})",
                        m.url
                    ));
                }
            }
            if !self.categories.contains(&m.category) {
                out.push(format!("{who}: unknown category {:?}", m.category));
            }
            if !names.insert(m.name.to_lowercase()) {
                out.push(format!("{who}: listed twice"));
            }
            if !urls.insert(m.url.to_lowercase()) {
                out.push(format!("{who}: its page is listed twice"));
            }
        }
        for c in &self.categories {
            if !self.mods.iter().any(|m| &m.category == c) {
                out.push(format!("category {c:?} has no entry"));
            }
        }
        out
    }

    /// The entries, category by category in the order of `categories`; within one,
    /// in the order of the file.
    pub fn by_category(&self) -> Vec<(&str, Vec<&Entry>)> {
        self.categories
            .iter()
            .map(|c| {
                (
                    c.as_str(),
                    self.mods.iter().filter(|m| &m.category == c).collect(),
                )
            })
            .filter(|(_, entries): &(&str, Vec<&Entry>)| !entries.is_empty())
            .collect()
    }
}

/// The list built into the program. An entry that fails `problems` would be a bug
/// the tests catch; should the file not parse at all, the list is empty.
pub fn built_in() -> &'static Catalog {
    static LIST: OnceLock<Catalog> = OnceLock::new();
    LIST.get_or_init(|| {
        Catalog::parse(include_str!("../../assets/mods-catalog.json")).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_list_is_sound() {
        let list = Catalog::parse(include_str!("../../assets/mods-catalog.json")).unwrap();
        assert_eq!(list.problems(), Vec::<String>::new());
        assert_eq!(&list, built_in());
        assert_eq!(list.hosts, ["github.com"]);
        for m in &list.mods {
            assert!(m.url.starts_with("https://github.com/"), "{}", m.url);
            assert!(
                !m.licence.is_empty() && !m.category.is_empty(),
                "{}",
                m.name
            );
        }
        // Every category is shown, in the file's order, and nothing is lost on the way.
        let shown = list.by_category();
        assert_eq!(
            shown.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            list.categories
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            shown.iter().map(|(_, e)| e.len()).sum::<usize>(),
            list.mods.len()
        );
        // Plain ASCII throughout: the bundled fonts have every character.
        for m in &list.mods {
            for text in [&m.name, &m.author, &m.about, &m.needs, &m.note, &m.licence] {
                assert!(text.is_ascii(), "{}: {text}", m.name);
            }
        }
    }

    #[test]
    fn the_two_hooks_and_the_trainer_are_listed_as_agreed() {
        let list = built_in();
        // Both hooks offer a mod menu while installing: the entry says how to decline.
        for (name, word) in [("ViceHook", "-Menu None"), ("VISE", "pick None")] {
            let hook = list.mods.iter().find(|m| m.name == name).expect(name);
            assert!(hook.note.contains(word), "{name}: {}", hook.note);
            assert_eq!(hook.category, "Script hooks and loaders");
        }
        // One trainer, in a category of its own so nobody takes it for anything else.
        let trainers: Vec<&Entry> = list
            .mods
            .iter()
            .filter(|m| m.category == "Trainers and mod menus")
            .collect();
        assert_eq!(trainers.len(), 1);
        assert_eq!(trainers[0].name, "Kerosene");
        assert_eq!(trainers[0].url, "https://github.com/ACDevkit/Kerosene");
        assert_eq!(
            trainers[0].about,
            "Trainer and mod menu. For single-player use."
        );
        assert_eq!(list.categories.last().unwrap(), "Trainers and mod menus");
    }

    #[test]
    fn a_bad_list_is_told_apart() {
        let entry = |name: &str, url: &str| Entry {
            name: name.into(),
            author: "someone".into(),
            url: url.into(),
            category: "Tools".into(),
            licence: "MIT".into(),
            about: "Does a thing.".into(),
            ..Entry::default()
        };
        let list = |mods: Vec<Entry>| Catalog {
            hosts: vec!["github.com".into()],
            categories: vec!["Tools".into()],
            mods,
            ..Catalog::default()
        };
        assert!(
            list(vec![entry("Fine", "https://github.com/someone/fine")])
                .problems()
                .is_empty()
        );
        for (url, why) in [
            ("http://github.com/someone/plain", "https"),
            ("https://example.org/someone/elsewhere", "not a listed host"),
            (
                "https://github.com.example.org/someone/x",
                "not a listed host",
            ),
            ("https://github.com/someone", "not a repository page"),
            (
                "https://github.com/someone/x/releases/download/v1/x.zip",
                "not a repository page",
            ),
            ("https://github.com/another/x", "not the author's own"),
        ] {
            let found = list(vec![entry("Odd", url)]).problems();
            assert!(found.iter().any(|p| p.contains(why)), "{url}: {found:?}");
        }
        let twice = list(vec![
            entry("Same", "https://github.com/someone/a"),
            entry("same", "https://github.com/someone/b"),
        ])
        .problems();
        assert!(
            twice.iter().any(|p| p.contains("listed twice")),
            "{twice:?}"
        );
        let mut bare = entry("Bare", "https://github.com/someone/bare");
        bare.licence.clear();
        bare.category = "Nowhere".into();
        let found = list(vec![bare]).problems();
        assert!(
            found.iter().any(|p| p.contains("no licence"))
                && found.iter().any(|p| p.contains("unknown category")),
            "{found:?}"
        );
        assert!(Catalog::parse("{ \"mods\": [ { \"download\": \"x\" } ] }").is_err());
    }
}
