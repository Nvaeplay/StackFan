//! The workspace items of a launcher window's right-click menu: split it
//! with a file manager or an open window, zoom into its part of a workspace
//! and back out, end the workspace, and pick the file manager for other apps.
//!
//! The menu is built as data (`build`) and its choice carried out by `run`,
//! the same two calls the launcher and `--workspace` (workspace_cli) make.

use std::ptr::null;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, HMENU, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
};

use crate::explorer_shell::{self, Provider};
use crate::settings;
use crate::win::wide;
use crate::workspace::{self, Command, MenuState, Refused, Split};

/// Menu ids from here up are workspace items; the launcher's own are below.
pub const FIRST_ID: usize = 1000;
const SPLIT_SIDE: usize = FIRST_ID;
const SPLIT_TOP: usize = FIRST_ID + 1;
const FOCUS: usize = FIRST_ID + 2;
const STEP_OUT: usize = FIRST_ID + 3;
const ROOT: usize = FIRST_ID + 4;
const END: usize = FIRST_ID + 5;
const PAIR_SIDE: usize = FIRST_ID + 100;
const PAIR_TOP: usize = FIRST_ID + 200;
const PREFER: usize = FIRST_ID + 300;
const OFFER: usize = FIRST_ID + 6;
const STOP: usize = FIRST_ID + 7;
/// At most this many open windows are offered to pair with.
const MAX_PAIRS: usize = 40;

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item { id: usize, label: String, grayed: bool, checked: bool },
    Separator,
    Sub { label: String, entries: Vec<Entry> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Run(Command),
    Prefer(Provider),
}

#[derive(Clone, Debug, Default)]
pub struct Menu {
    pub entries: Vec<Entry>,
    acts: Vec<(usize, Act)>,
}

impl Menu {
    fn item(&mut self, id: usize, label: impl Into<String>, grayed: bool, act: Option<Act>) -> Entry {
        if let Some(a) = act.filter(|_| !grayed) {
            self.acts.push((id, a));
        }
        Entry::Item { id, label: label.into(), grayed, checked: false }
    }

    /// Every item, submenus included, as (id, label, grayed), for the command line.
    pub fn items(&self) -> Vec<(usize, String, bool)> {
        fn walk(entries: &[Entry], prefix: &str, out: &mut Vec<(usize, String, bool)>) {
            for e in entries {
                match e {
                    Entry::Item { id, label, grayed, .. } => out.push((*id, format!("{prefix}{label}"), *grayed)),
                    Entry::Sub { label, entries } => walk(entries, &format!("{prefix}{label} > "), out),
                    Entry::Separator => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.entries, "", &mut out);
        out
    }
}

/// The workspace items for window `hwnd`. `others` are the other open
/// windows (handle, title) it could be paired with.
pub fn build(hwnd: HWND, others: &[(HWND, String)]) -> Menu {
    let state = workspace::menu_state(hwnd);
    let installed = explorer_shell::installed();
    let others: Vec<(HWND, String)> =
        others.iter().filter(|(h, _)| *h != hwnd && !workspace::is_member(*h)).take(MAX_PAIRS).cloned().collect();
    build_from(state, &installed, settings::get().file_manager, &others)
}

/// `build`, given what it looks up.
pub fn build_from(state: MenuState, installed: &[Provider], preferred: Provider, others: &[(HWND, String)]) -> Menu {
    let mut m = Menu::default();
    let mut entries = Vec::new();
    let can = state.eligible && !state.busy;
    let name = state.provider.map_or("a file manager", |p| p.name());
    // Files hands a new window request to the Files window already open, so
    // a Files window can't get a second one.
    let reuses = state.provider == Some(Provider::Files) && state.source == Some(Provider::Files);
    let note = if state.busy {
        " (opening...)"
    } else if !state.installed {
        " (not installed)"
    } else if reuses {
        " (Files reuses this window: use Split with an open window)"
    } else {
        ""
    };
    let open = can && state.installed && !reuses;
    if state.waiting {
        entries.push(m.item(STOP, format!("Stop waiting for {name}"), false, Some(Act::Run(Command::End))));
    }
    if let Some(o) = state.offer {
        let how = match o.how {
            Split::SideBySide => "side by side",
            Split::TopBottom => "top and bottom",
        };
        let label = format!("Put the new {} window here, {how} (check it's the one just opened)", o.provider.name());
        entries.push(m.item(OFFER, label, !can, Some(Act::Run(Command::Pair(o.window.hwnd, o.how)))));
    }
    entries.push(m.item(SPLIT_SIDE, format!("Split with {name}: side by side{note}"), !open, Some(Act::Run(Command::Split(Split::SideBySide)))));
    entries.push(m.item(SPLIT_TOP, format!("Split with {name}: top and bottom{note}"), !open, Some(Act::Run(Command::Split(Split::TopBottom)))));
    for (base, label, how) in
        [(PAIR_SIDE, "Split with an open window: side by side", Split::SideBySide), (PAIR_TOP, "Split with an open window: top and bottom", Split::TopBottom)]
    {
        let mut sub = Vec::new();
        for (n, (h, title)) in others.iter().enumerate() {
            sub.push(m.item(base + n, short(title), !can, Some(Act::Run(Command::Pair(*h, how)))));
        }
        if sub.is_empty() {
            sub.push(m.item(base + 99, "(no other open windows)", true, None));
        }
        entries.push(Entry::Sub { label: label.into(), entries: sub });
    }
    if state.member {
        entries.push(Entry::Separator);
        entries.push(m.item(FOCUS, "Focus this region", false, Some(Act::Run(Command::Focus))));
        entries.push(m.item(STEP_OUT, "Step out", !state.can_step_out, Some(Act::Run(Command::StepOut))));
        entries.push(m.item(ROOT, "Show the whole arrangement", !state.zoomed, Some(Act::Run(Command::Root))));
        entries.push(m.item(END, "End the arrangement (windows stay open)", false, Some(Act::Run(Command::End))));
    }
    let mut prefer = Vec::new();
    for (n, &p) in installed.iter().enumerate() {
        let id = PREFER + n;
        m.acts.push((id, Act::Prefer(p)));
        prefer.push(Entry::Item { id, label: p.name().into(), grayed: false, checked: p == preferred });
    }
    if !prefer.is_empty() {
        entries.push(Entry::Sub { label: "File manager for other apps".into(), entries: prefer });
    }
    m.entries = entries;
    m
}

fn short(title: &str) -> String {
    let t: String = title.chars().take(60).collect();
    let t = if t.len() < title.len() { format!("{t}...") } else { t };
    // `&` would underline the next letter in a menu.
    t.replace('&', "&&")
}

/// Adds `entries` to a Win32 popup menu.
///
/// # Safety
/// `menu` must be a valid menu handle.
pub unsafe fn append(menu: HMENU, entries: &[Entry]) {
    for e in entries {
        unsafe {
            match e {
                Entry::Item { id, label, grayed, checked } => {
                    let flags = MF_STRING | if *grayed { MF_GRAYED } else { 0 } | if *checked { MF_CHECKED } else { 0 };
                    AppendMenuW(menu, flags, *id, wide(label).as_ptr());
                }
                Entry::Separator => {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
                Entry::Sub { label, entries } => {
                    let sub = CreatePopupMenu();
                    append(sub, entries);
                    AppendMenuW(menu, MF_POPUP, sub as usize, wide(label).as_ptr());
                }
            }
        }
    }
}

/// Carries out item `id` of `menu`, built for window `hwnd`. None if `id`
/// isn't one of its (enabled) items.
pub fn run(hwnd: HWND, menu: &Menu, id: usize) -> Option<Result<(), Refused>> {
    let act = menu.acts.iter().find(|a| a.0 == id)?.1;
    Some(match act {
        Act::Run(cmd) => workspace::command(hwnd, cmd),
        Act::Prefer(p) => {
            let mut s = settings::get();
            s.file_manager = p;
            settings::set(s);
            crate::log!("workspace: other apps now split with {}", p.name());
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(m: &Menu) -> Vec<String> {
        m.items().into_iter().map(|i| i.1).collect()
    }

    #[test]
    fn an_app_offers_the_preferred_manager_and_open_windows() {
        let state = MenuState { eligible: true, provider: Some(Provider::Arke), installed: true, ..MenuState::default() };
        let other = (0x10 as HWND, "Notes & more".to_string());
        let m = build_from(state, &[Provider::Explorer, Provider::Arke], Provider::Arke, &[other]);
        let l = labels(&m);
        assert!(l.contains(&"Split with Arke: side by side".to_string()), "{l:?}");
        assert!(l.contains(&"Split with an open window: top and bottom > Notes && more".to_string()), "{l:?}");
        assert!(!l.iter().any(|x| x.starts_with("Focus")), "not in a workspace yet: {l:?}");
        // The preference is checked on Arke and both managers can be picked.
        let checked: Vec<_> = m
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Sub { entries, .. } => Some(entries.clone()),
                _ => None,
            })
            .flatten()
            .filter_map(|e| match e {
                Entry::Item { label, checked: true, .. } => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(checked, vec!["Arke".to_string()]);
        assert_eq!(m.acts.iter().find(|a| a.0 == PAIR_TOP).map(|a| a.1), Some(Act::Run(Command::Pair(0x10 as HWND, Split::TopBottom))));
    }

    #[test]
    fn a_member_gets_focus_step_out_and_end() {
        let state = MenuState { eligible: true, member: true, provider: Some(Provider::Explorer), installed: true, ..MenuState::default() };
        let m = build_from(state, &[Provider::Explorer], Provider::Explorer, &[]);
        let items = m.items();
        let grayed = |label: &str| items.iter().find(|i| i.1 == label).map(|i| i.2);
        assert_eq!(grayed("Focus this region"), Some(false));
        assert_eq!(grayed("Step out"), Some(true), "nothing to step out of at the root");
        assert_eq!(grayed("End the arrangement (windows stay open)"), Some(false));
        assert!(m.acts.iter().all(|a| a.0 != STEP_OUT), "grayed items do nothing");
    }

    #[test]
    fn a_manager_that_isnt_installed_is_named_but_not_offered() {
        let state = MenuState { eligible: true, provider: Some(Provider::DirectoryOpus), ..MenuState::default() };
        let m = build_from(state, &[Provider::Explorer], Provider::DirectoryOpus, &[(0x10 as HWND, "x".into())]);
        let items = m.items();
        assert!(items.contains(&(SPLIT_SIDE, "Split with Directory Opus: side by side (not installed)".into(), true)), "{items:?}");
        // Pairing with an open window still works.
        assert!(items.iter().any(|i| i.0 == PAIR_SIDE && !i.2));
    }

    #[test]
    fn an_unproven_window_is_offered_for_confirmation() {
        let window = crate::explorer_shell::WindowId { hwnd: 0x20 as HWND, pid: 1, tid: 1 };
        let offer = workspace::Offer { target: window, window, how: Split::TopBottom, provider: Provider::DirectoryOpus };
        let state = MenuState {
            eligible: true,
            installed: true,
            provider: Some(Provider::DirectoryOpus),
            offer: Some(offer),
            ..MenuState::default()
        };
        let m = build_from(state, &[Provider::Explorer, Provider::DirectoryOpus], Provider::DirectoryOpus, &[]);
        let first = &m.items()[0];
        assert_eq!(first.1, "Put the new Directory Opus window here, top and bottom (check it's the one just opened)");
        let act = m.acts.iter().find(|a| a.0 == first.0).map(|a| a.1);
        assert_eq!(act, Some(Act::Run(Command::Pair(0x20 as HWND, Split::TopBottom))));
    }

    #[test]
    fn a_files_window_isnt_offered_a_second_files_window() {
        let state = MenuState {
            eligible: true,
            installed: true,
            provider: Some(Provider::Files),
            source: Some(Provider::Files),
            ..MenuState::default()
        };
        let m = build_from(state, &[Provider::Explorer, Provider::Files], Provider::Explorer, &[]);
        let items = m.items();
        assert!(items.contains(&(SPLIT_TOP, "Split with Files: top and bottom (Files reuses this window: use Split with an open window)".into(), true)), "{items:?}");
    }

    #[test]
    fn waiting_for_a_file_manager_can_be_stopped() {
        let state = MenuState { eligible: true, installed: true, busy: true, waiting: true, provider: Some(Provider::Arke), ..MenuState::default() };
        let m = build_from(state, &[Provider::Explorer, Provider::Arke], Provider::Explorer, &[]);
        let stop = m.items().into_iter().find(|i| i.0 == STOP).unwrap();
        assert_eq!((stop.1.as_str(), stop.2), ("Stop waiting for Arke", false));
        assert_eq!(m.acts.iter().find(|a| a.0 == STOP).map(|a| a.1), Some(Act::Run(Command::End)));
    }

    #[test]
    fn nothing_splits_while_a_file_manager_is_opening() {
        let state = MenuState { eligible: true, busy: true, provider: Some(Provider::Explorer), installed: true, ..MenuState::default() };
        let m = build_from(state, &[Provider::Explorer], Provider::Explorer, &[(0x10 as HWND, "x".into())]);
        assert!(m.items().iter().filter(|i| i.1.starts_with("Split")).all(|i| i.2));
    }
}
