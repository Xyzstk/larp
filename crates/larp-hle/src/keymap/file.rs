//! The player's file (`keymappings.xml`): only the keys that differ from the
//! table's, two slots per binding.

use std::collections::HashMap;
use std::path::PathBuf;

use super::table::{Binding, is_bindable, name_of, parse_key};

/// One entry of the file as it is written there.
pub(super) type Entry = (String, [Option<String>; 2]);

/// Where the player's file is: `LARP_KEYMAP_FILE`, else `keymappings.xml` in
/// the folder above the program's.
pub(super) fn user_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LARP_KEYMAP_FILE").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.parent()?.join("keymappings.xml"))
}

/// The `<Item key="...">` entries of a `CustomMappings` file: id -> two slots.
pub(super) fn parse_user(text: &str) -> Result<Vec<Entry>, String> {
    /// The tags and texts of the file (no entities, no comments: what a `CustomMappings` file holds).
    #[derive(Debug, PartialEq)]
    enum Tok {
        Open(String, Option<String>),
        Empty(String),
        Close(String),
        Text(String),
    }
    let mut toks = Vec::new();
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        let txt = rest[..lt].trim();
        if !txt.is_empty() {
            toks.push(Tok::Text(txt.to_owned()));
        }
        let gt = rest[lt..].find('>').ok_or("unterminated tag")? + lt;
        let tag = rest[lt + 1..gt].trim();
        rest = &rest[gt + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            toks.push(Tok::Close(name.trim().to_owned()));
            continue;
        }
        let (body, empty) = match tag.strip_suffix('/') {
            Some(b) => (b.trim(), true),
            None => (tag, false),
        };
        let name = body.split_whitespace().next().unwrap_or("").to_owned();
        let key = body
            .find("key=\"")
            .and_then(|at| body[at + 5..].split('"').next())
            .map(str::to_owned);
        toks.push(if empty { Tok::Empty(name) } else { Tok::Open(name, key) });
    }
    let start = toks
        .iter()
        .position(|t| matches!(t, Tok::Open(n, _) | Tok::Empty(n) if n == "Actions"))
        .ok_or("no <Actions>")?;
    if matches!(toks[start], Tok::Empty(_)) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut i = start + 1;
    let item = |t: Option<&Tok>| matches!(t, Some(Tok::Open(n, None)) if n == "Item");
    let close = |t: Option<&Tok>| matches!(t, Some(Tok::Close(n)) if n == "Item");
    while let Some(tok) = toks.get(i) {
        let id = match tok {
            Tok::Close(n) if n == "Actions" => break,
            Tok::Open(n, Some(key)) if n == "Item" => key.clone(),
            other => return Err(format!("unexpected {other:?} in <Actions>")),
        };
        i += 1;
        let mut slots: [Option<String>; 2] = [None, None];
        for slot in &mut slots {
            match toks.get(i) {
                Some(Tok::Empty(n)) if n == "Item" => i += 1,
                t if item(t) => {
                    i += 1;
                    // `<Item>KEY</Item>` entries; the first is the key (more = a chord).
                    while item(toks.get(i)) {
                        if let (Some(Tok::Text(k)), true) = (toks.get(i + 1), close(toks.get(i + 2))) {
                            if slot.is_none() {
                                *slot = Some(k.clone());
                            }
                            i += 3;
                        } else {
                            return Err(format!("{id}: a key is not <Item>KEY</Item>"));
                        }
                    }
                    if !close(toks.get(i)) {
                        return Err(format!("{id}: slot not closed"));
                    }
                    i += 1;
                }
                other => return Err(format!("{id}: slot is {other:?}")),
            }
        }
        if !close(toks.get(i)) {
            return Err(format!("{id}: not two slots"));
        }
        i += 1;
        out.push((id, slots));
    }
    Ok(out)
}

fn render_entry(out: &mut String, id: &str, slots: &[Option<String>; 2]) {
    out.push_str(&format!("    <Item key=\"{id}\">\r\n"));
    for slot in slots {
        match slot {
            Some(k) => out.push_str(&format!("      <Item>\r\n        <Item>{k}</Item>\r\n      </Item>\r\n")),
            None => out.push_str("      <Item />\r\n"),
        }
    }
    out.push_str("    </Item>\r\n");
}

/// The file for `bindings`: what differs from the table, then the entries
/// `kept` as they were, unless their binding has keys of its own now.
pub(super) fn render_user(bindings: &[Binding], kept: &[Entry]) -> String {
    let changed: Vec<&Binding> = bindings.iter().filter(|b| b.differs()).collect();
    let kept: Vec<&Entry> = kept.iter().filter(|(id, _)| changed.iter().all(|b| b.id != *id)).collect();
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\r\n<CustomMappings>\r\n");
    if changed.is_empty() && kept.is_empty() {
        s.push_str("  <Actions />\r\n");
    } else {
        s.push_str("  <Actions>\r\n");
        for b in changed {
            render_entry(&mut s, &b.id, &b.keys.map(|k| k.map(name_of)));
        }
        for (id, slots) in kept {
            render_entry(&mut s, id, slots);
        }
        s.push_str("  </Actions>\r\n");
    }
    s.push_str("</CustomMappings>\r\n");
    s
}

/// The file's entries into the bindings, by id: how many were used, and the
/// entries with an id or a key this version does not know. Those change
/// nothing: a misspelt key does not take the action's key away.
pub(super) fn apply_user(
    bindings: &mut [Binding],
    by_id: &HashMap<String, usize>,
    entries: Vec<Entry>,
) -> (usize, Vec<Entry>) {
    let mut used = 0;
    let mut kept = Vec::new();
    for (id, slots) in entries {
        let keys = slots.each_ref().map(|s| match s {
            None => Some(None),
            Some(name) => parse_key(name).filter(|&k| is_bindable(k)).map(Some),
        });
        match (by_id.get(&id), keys) {
            (Some(&i), [Some(a), Some(b)]) => {
                bindings[i].keys = [a, b];
                used += 1;
            }
            _ => kept.push((id, slots)),
        }
    }
    (used, kept)
}
