// SPDX-License-Identifier: GPL-3.0-or-later
//! Named places where a test can make a file operation fail, to prove that what
//! was half done is put back. In a normal build `check` always succeeds and
//! compiles to nothing.

#[cfg(test)]
thread_local! {
    static ARMED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Fails when a test armed `"<place> <item>"`; otherwise does nothing.
#[inline]
pub(crate) fn check(_place: &str, _item: &str) -> std::io::Result<()> {
    #[cfg(test)]
    {
        let name = format!("{_place} {_item}");
        if ARMED.with(|a| a.borrow().contains(&format!("kill {name}"))) {
            panic!("killed at {name}");
        }
        if ARMED.with(|a| a.borrow().contains(&name)) {
            return Err(std::io::Error::other(format!("injected failure at {name}")));
        }
    }
    Ok(())
}

/// Makes the named places fail on this thread until `disarm`. `"kill <place> <item>"`
/// panics there instead: what follows does not run, as when the launcher is killed.
#[cfg(test)]
pub(crate) fn arm(places: &[&str]) {
    ARMED.with(|a| *a.borrow_mut() = places.iter().map(|p| (*p).to_owned()).collect());
}

#[cfg(test)]
pub(crate) fn disarm() {
    ARMED.with(|a| a.borrow_mut().clear());
}
