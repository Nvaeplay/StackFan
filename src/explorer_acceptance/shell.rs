//! The Explorer adapter's pure parts under conditions its own tests leave
//! out: the user opening or closing Explorer windows while StackFan waits
//! for its own, and folder arguments that must reach Explorer intact.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LocalFree};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

use std::path::Path;

use crate::explorer_shell::{
    Answer, FolderCheck, Frame, Launch, Opened, Plan, Progress, Provider, Shell, Source, WindowId, assess, assess_final, choose_provider, Want, dir_argument,
    launch_command, provider_from, run, wants_source_folder,
};

/// Explorer frames all live in one explorer.exe, each on its own thread.
fn id(n: usize) -> WindowId {
    WindowId { hwnd: n as HWND, pid: 4242, tid: 9000 + n as u32 }
}

fn frame(n: usize, tabs: usize, folder: Option<&str>) -> Frame {
    Frame { id: id(n), tabs, folder: folder.map(String::from), shown: true }
}

/// A program launch's argument string (a protocol launch's whole URI).
fn args_of(l: &Launch) -> String {
    match l {
        Launch::Program { args, .. } => args.clone(),
        Launch::Uri(u) => u.clone(),
    }
}

fn window(n: usize, confirmed: bool) -> Progress {
    let folder = if confirmed { FolderCheck::Confirmed } else { FolderCheck::Default };
    Progress::Done(Opened::Window { window: id(n), folder })
}

/// A user opening a tab in their own window before StackFan's window shows
/// up ends the wait as `Tab`: nothing is adopted (safe), but the window
/// StackFan asked for still opens a moment later and is left alone.
#[test]
fn a_tab_the_user_opens_meanwhile_ends_the_wait_without_adopting() {
    let before = [frame(1, 1, Some("D:\\work"))];
    let user_tab = [frame(1, 2, Some("D:\\work"))];
    assert_eq!(assess(&before, &user_tab, Want::Folder("D:\\work")), Progress::Done(Opened::Tab { frame: id(1) }));
}

/// The user closes one Explorer window and opens another while StackFan
/// waits for a folder: the user's shows another folder, so StackFan keeps
/// waiting, and once its own appears too it claims neither.
#[test]
fn the_users_new_window_is_never_taken_for_ours_when_a_folder_was_asked_for() {
    let before = [frame(1, 1, Some("D:\\work"))];
    let users = [frame(2, 1, Some("E:\\photos"))];
    assert_eq!(assess(&before, &users, Want::Folder("D:\\work")), Progress::Waiting);
    let both = [frame(2, 1, Some("E:\\photos")), frame(3, 1, Some("D:\\work"))];
    assert_eq!(assess(&before, &both, Want::Folder("D:\\work")), Progress::Done(Opened::Ambiguous));
    assert_eq!(assess_final(&before, &users, &Answer::NoReply), Opened::Ambiguous);
}

/// The user's own new window on the very folder asked for can't be told from
/// StackFan's and is claimed. Only a link from the launch to the window
/// (process, start time) could tell them apart.
#[test]
fn a_user_window_on_the_same_folder_is_indistinguishable() {
    let before = [frame(1, 1, Some("D:\\work"))];
    let users = [frame(1, 1, Some("D:\\work")), frame(2, 1, Some("D:\\work"))];
    assert_eq!(assess(&before, &users, Want::Folder("D:\\work")), window(2, true));
}

/// Splitting an app with Explorer (no folder asked for): a lone new window
/// can't be told from one the user opened, so it's only reported as Default,
/// which the launcher asks the user to confirm before moving it.
#[test]
fn with_no_folder_asked_for_a_lone_new_window_is_only_a_default() {
    let before = [frame(1, 1, Some(r"D:\work"))];
    let users = [frame(1, 1, Some(r"D:\work")), frame(2, 1, Some(r"E:\photos"))];
    assert_eq!(assess(&before, &users, Want::Any), window(2, false));
}

/// "Open File Explorer to" set to a real folder (a OneDrive folder, say):
/// Explorer's own default window is reported as Default too, not lost.
#[test]
fn a_default_window_opening_on_a_real_folder_is_reported_as_default() {
    let before = [frame(1, 1, None)];
    let ours = [frame(1, 1, None), frame(2, 1, Some(r"C:\Users\u\OneDrive"))];
    assert_eq!(assess(&before, &ours, Want::Any), window(2, false));
}

/// Two windows on one folder are told apart by handle, not by folder or title.
#[test]
fn two_new_windows_on_one_folder_are_ambiguous_not_merged() {
    let before = [frame(1, 1, Some("D:\\work"))];
    let twins = [frame(1, 1, Some("D:\\work")), frame(2, 1, Some("D:\\work")), frame(3, 1, Some("D:\\work"))];
    assert_eq!(assess(&before, &twins, Want::Folder("D:\\work")), Progress::Done(Opened::Ambiguous));
    assert_ne!(twins[1].id, twins[2].id);
}

/// Explorer reads the folder back in its own spelling: case and a trailing
/// backslash may differ; Unicode and UNC paths still match.
#[test]
fn folders_match_across_case_trailing_backslashes_unicode_and_unc() {
    let cases = [
        ("C:\\Temp\\ünï 漢字 dir", "c:\\TEMP\\ÜNÏ 漢字 DIR\\"),
        ("\\\\server\\share\\a b", "\\\\SERVER\\share\\A B\\"),
        ("C:\\", "c:\\"),
    ];
    for (want, got) in cases {
        let before = [frame(1, 1, None)];
        let now = [frame(1, 1, None), frame(2, 1, Some(got))];
        assert_eq!(assess(&before, &now, Want::Folder(want)), window(2, true), "{want} vs {got}");
    }
}

/// A new window that stays hidden or cloaked (opened on another virtual
/// desktop) is never claimed, even when the wait ends.
#[test]
fn a_window_that_never_shows_is_a_timeout_not_a_claim() {
    let before = [frame(1, 1, None)];
    let hidden = [frame(1, 1, None), Frame { shown: false, ..frame(2, 1, Some("D:\\work")) }];
    assert_eq!(assess(&before, &hidden, Want::Folder("D:\\work")), Progress::Waiting);
    assert_eq!(assess_final(&before, &hidden, &Answer::NoReply), Opened::TimedOut);
}

/// "Launch folder windows in a separate process" off: explorer.exe hands the
/// open to the running Explorer and exits. The new frame lives in the old
/// process and is still found, since frames are compared by handle.
#[test]
fn an_open_forwarded_to_the_running_explorer_is_still_found() {
    struct Forwarding(u32);
    impl Shell for Forwarding {
        fn frames(&mut self) -> Option<Vec<Frame>> {
            self.0 += 1;
            Some(if self.0 < 3 { vec![frame(1, 1, None)] } else { vec![frame(1, 1, None), frame(2, 1, Some(r"D:\work"))] })
        }
        fn read_folder(&mut self, _: WindowId) -> Answer {
            Answer::NoReply
        }
        fn source_ok(&mut self) -> bool {
            true
        }
        fn launch(&mut self, _: &Launch) -> bool {
            true
        }
        fn wait(&mut self, _: Duration) {}
        fn elapsed(&mut self) -> Duration {
            Duration::from_millis(100 * self.0 as u64)
        }
    }
    let folder = r"D:\work";
    let launch = launch_command(Provider::Explorer, Some(folder), Path::new(r"C:\Windows\explorer.exe")).unwrap();
    let plan = Plan::new(Provider::Explorer, launch, Some(folder));
    let got = run(&mut Forwarding(0), &plan, &AtomicBool::new(false));
    assert_eq!(got, Opened::Window { window: id(2), folder: FolderCheck::Confirmed });
    assert_eq!(id(2).pid, id(1).pid);
}

/// Splits a command line the standard Windows way. CommandLineToArgvW is a
/// pure string function: it touches no window or process.
fn argv(command_line: &str) -> Vec<String> {
    let wide: Vec<u16> = command_line.encode_utf16().chain([0]).collect();
    let mut n = 0;
    let list = unsafe { CommandLineToArgvW(wide.as_ptr(), &mut n) };
    assert!(!list.is_null());
    let out = (0..n as usize)
        .map(|i| unsafe {
            let p = *list.add(i);
            let len = (0..).take_while(|&k| *p.add(k) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        })
        .collect();
    unsafe { LocalFree(list as _) };
    out
}

/// The folder argument comes back as one argument naming the same folder
/// under the standard command-line rules. Explorer has its own parser (it
/// splits on commas outside quotes); this checks that nothing splits or
/// escapes, not what Explorer itself does.
#[test]
fn folder_arguments_survive_the_command_line() {
    for folder in [
        "C:\\",
        "C:",
        "D:\\Some Dir\\",
        "C:\\Temp\\ünï 漢字 dir",
        "\\\\server\\share\\a b\\",
        "\\\\server\\share",
        "C:\\a,b\\c;d",
        "C:\\trailing\\\\",
        "C:\\with 'quote' & ^caret% %PATH%",
    ] {
        let arg = dir_argument(folder);
        let parsed = argv(&format!("explorer.exe {arg}"));
        assert_eq!(parsed.len(), 2, "{folder:?} became {parsed:?}");
        let back = parsed[1].trim_end_matches('\\').to_lowercase();
        let want = folder.trim_end_matches('\\').to_lowercase();
        assert_eq!(back, want, "{folder:?} read back as {:?}", parsed[1]);
    }
}

// Providers.

/// The Arc browser and look-alikes never count as Arke (or any manager):
/// the program and the window class must both match.
#[test]
fn only_a_real_manager_window_counts_as_one() {
    let arc = r"C:\Program Files\WindowsApps\TheBrowserCompany.Arc_1.0.0.0_x64__ttt1ap7aakyb4\Arc.exe";
    for (exe, class) in [
        (arc, "Chrome_WidgetWin_1"),
        (arc, "ArkeWindow"),
        (r"C:\Users\u\AppData\Local\Programs\Arke\arke.exe", "Chrome_WidgetWin_1"),
        (r"C:\Users\u\AppData\Local\Programs\Arke\arke.exe", "ArkeWindow.Popup"),
        (r"C:\Tools\arc.exe", "ArkeWindow"),
        (r"C:\Tools\arke.exe.old", "ArkeWindow"),
        (r"C:\Windows\explorer.exe", "Chrome_WidgetWin_1"),
        (r"C:\Tools\notexplorer.exe", "CabinetWClass"),
        (r"C:\Tools\Files.exe", "WinUIDesktopWin32WindowClass"),
        (r"C:\Program Files\WindowsApps\Microsoft.Photos_1_x64__8w\Files.exe", "WinUIDesktopWin32WindowClass"),
        (r"C:\GPSoftware\Directory Opus\dopusrt.exe", "dopus.lister"),
        ("", "CabinetWClass"),
    ] {
        assert_eq!(provider_from(exe, class), None, "{exe} [{class}]");
    }
    for (exe, class, p) in [
        (r"C:\WINDOWS\EXPLORER.EXE", "CabinetWClass", Provider::Explorer),
        (r"C:\Users\Ünï 漢字\AppData\Local\Programs\Arke\Arke.exe", "ArkeWindow", Provider::Arke),
        (r"C:/Program Files/GPSoftware/Directory Opus/dopus.exe", "dopus.lister", Provider::DirectoryOpus),
        (r"C:\totalcmd\TOTALCMD64.EXE", "TTOTAL_CMD", Provider::TotalCommander),
        (r"C:\Program Files\WindowsApps\Files_3.9.1.0_x64__1y0xx7n9077q4\Files.exe", "WinUIDesktopWin32WindowClass", Provider::Files),
    ] {
        assert_eq!(provider_from(exe, class), Some(p), "{exe} [{class}]");
    }
}

/// Splitting a manager's window opens that manager; an app's window opens
/// the preferred one or Explorer; an uninstalled one is never swapped.
#[test]
fn the_manager_is_chosen_from_the_source_then_the_preference() {
    let all = Provider::ALL;
    for p in all {
        assert_eq!(choose_provider(Source::Manager(p), Some(Provider::Arke), &all), Some(p));
        assert_eq!(choose_provider(Source::App, Some(p), &all), Some(p));
    }
    assert_eq!(choose_provider(Source::App, None, &all), Some(Provider::Explorer));
    let only_explorer = [Provider::Explorer];
    assert_eq!(choose_provider(Source::App, Some(Provider::Arke), &only_explorer), None);
    assert_eq!(choose_provider(Source::Manager(Provider::TotalCommander), None, &only_explorer), None);
}

/// What `open_now` decides before launching anything, for a source window
/// showing D:\work: the launch, or Unsupported. Mirrors open_now's steps
/// from the pure functions it calls.
fn decision(source: Source, provider: Provider, manager_windows_open: bool) -> Result<Launch, Opened> {
    let folder = wants_source_folder(source, provider).then_some(r"D:\work");
    let launch = launch_command(provider, folder, Path::new(r"X:\m.exe")).ok_or(Opened::Unsupported)?;
    if provider == Provider::Files && manager_windows_open {
        return Err(Opened::Unsupported);
    }
    Ok(launch)
}

/// Directory Opus without a folder (an Opus window or an app with Opus
/// preferred) opens a new default Lister.
#[test]
fn directory_opus_opens_a_default_lister() {
    for source in [Source::Manager(Provider::DirectoryOpus), Source::App] {
        let l = decision(source, Provider::DirectoryOpus, true).unwrap();
        assert_eq!(args_of(&l), "/cmd Go NEW");
    }
}

/// Files may only be launched with no Files window open, but splitting a
/// Files window means one is open: a Files window can never split.
#[test]
fn a_files_window_can_never_split_with_files() {
    assert_eq!(decision(Source::Manager(Provider::Files), Provider::Files, true).err(), Some(Opened::Unsupported));
    assert!(decision(Source::App, Provider::Files, false).is_ok());
}

/// Same-manager splits pass the folder only where it can be read.
#[test]
fn same_manager_splits_open_the_same_folder_where_it_can_be_read() {
    let arke = decision(Source::Manager(Provider::Arke), Provider::Arke, true).unwrap();
    assert_eq!(args_of(&arke), r"--new-window D:\work");
    let explorer = decision(Source::Manager(Provider::Explorer), Provider::Explorer, true).unwrap();
    assert_eq!(args_of(&explorer), r#""D:\work""#);
    let tc = decision(Source::Manager(Provider::TotalCommander), Provider::TotalCommander, true).unwrap();
    assert_eq!(args_of(&tc), "/N", "Total Commander's folder isn't read: a new window on its start folder");
    let app = decision(Source::App, Provider::Arke, true).unwrap();
    assert_eq!(args_of(&app), "--new-window");
}

/// Arke and Files read their command line with the standard rules: the
/// folder comes back exactly, whatever it holds.
#[test]
fn arke_and_files_get_the_folder_back_exactly() {
    for folder in [
        r"C:\",
        r"D:\Some Dir\",
        r"C:\Temp\ünï 漢字 dir",
        r"\\server\share\a b\",
        r"\\server\share",
        r"C:\a,b;c %PATH% & ^ 'q'",
        "C:\\tab\there",
    ] {
        let l = launch_command(Provider::Arke, Some(folder), Path::new(r"X:\m.exe")).unwrap();
        let parsed = argv(&format!("m.exe {}", args_of(&l)));
        assert_eq!(parsed[1..], ["--new-window".to_string(), folder.to_string()], "{folder:?}: {}", args_of(&l));
        // Files takes the folder in its own new-window URI, percent-encoded.
        let files = launch_command(Provider::Files, Some(folder), Path::new(r"X:\Files.exe")).unwrap();
        assert!(matches!(&files, Launch::Uri(u) if u.contains("?folder=") && !u.contains(' ')), "{folder:?}: {files:?}");
    }
}

/// Total Commander and Directory Opus get a quoted folder in their own
/// syntax; a drive root stays bare so its backslash survives.
#[test]
fn total_commander_and_opus_quote_the_folder_in_their_own_syntax() {
    let tc = |f| args_of(&launch_command(Provider::TotalCommander, Some(f), Path::new("t.exe")).unwrap());
    assert_eq!(tc(r"D:\Some Dir\"), r#"/N /L="D:\Some Dir""#);
    assert_eq!(tc(r"C:\"), r"/N /L=C:\");
    assert_eq!(tc(r"\\server\share\ünï"), r#"/N /L="\\server\share\ünï""#);
    let opus = |f| args_of(&launch_command(Provider::DirectoryOpus, Some(f), Path::new("d.exe")).unwrap());
    assert_eq!(opus(r"D:\Some Dir\"), r#"/open "D:\Some Dir""#);
}
