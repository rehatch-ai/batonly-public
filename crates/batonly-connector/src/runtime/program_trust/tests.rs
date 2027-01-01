//! Tests of the trust check (#1342).

use std::path::{Path, PathBuf};

use super::windows::{self as win, Applies};
use super::*;

/// A host whose group answers and volumes are set by the test.
struct Fake {
    /// What [`Host::group_only_me`] answers for every group.
    group: Option<bool>,
    /// What [`Host::on_network_volume`] answers.
    network: Option<bool>,
    /// Where `#!/usr/bin/env` names are looked up.
    path: Vec<PathBuf>,
    /// What [`Host::is_admin`] answers.
    admin: bool,
    /// The owner uid to judge every path as, when set (wrong-owner tests).
    owner: Option<u32>,
    /// What [`Host::acl_writers`] answers.
    acl: Option<Problem>,
    /// macOS lists as the host would answer them (listed, all listed,
    /// texts, all read); `None`: the system's own tools.
    acls: Option<AclAnswer>,
}

type AclAnswer = (Vec<PathBuf>, bool, Vec<(PathBuf, String)>, bool);

impl Default for Fake {
    fn default() -> Self {
        Self {
            group: Some(true),
            network: Some(false),
            path: vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
            admin: false,
            owner: None,
            acl: None,
            acls: None,
        }
    }
}

impl Host for Fake {
    fn group_only_me(&self, _gid: u32) -> Option<bool> {
        self.group
    }
    fn on_network_volume(&self, _path: &Path) -> Option<bool> {
        self.network
    }
    fn owner_sid(&self, _path: &Path) -> Result<String, String> {
        Err("not in this test".into())
    }
    fn dacl(&self, _path: &Path) -> Result<String, String> {
        Err("not in this test".into())
    }
    fn my_sid(&self) -> Result<String, String> {
        Err("not in this test".into())
    }
    fn system_path(&self) -> Vec<PathBuf> {
        self.path.clone()
    }
    fn is_admin(&self, _uid: u32) -> bool {
        self.admin
    }
    fn owner_uid(&self, _path: &Path, actual: u32) -> u32 {
        self.owner.unwrap_or(actual)
    }
    fn acl_writers(&self, _path: &Path, _g: &dyn Fn(u32) -> Option<bool>) -> Option<Problem> {
        self.acl
    }
    // The system's own: on macOS the real tools read the real lists the
    // tests make with `chmod +a`; elsewhere there are none to read.
    fn acl_listed(&self, paths: &[PathBuf], deadline: std::time::Instant) -> Partial<PathBuf> {
        if let Some((listed, all, _, _)) = &self.acls {
            return (listed.clone(), *all);
        }
        System {
            scratch: Path::new("/"),
        }
        .acl_listed(paths, deadline)
    }
    fn acl_texts(
        &self,
        paths: &[PathBuf],
        deadline: std::time::Instant,
    ) -> Partial<(PathBuf, String)> {
        if let Some((_, _, texts, all)) = &self.acls {
            return (texts.clone(), *all);
        }
        System {
            scratch: Path::new("/"),
        }
        .acl_texts(paths, deadline)
    }
    fn acl_exempt(&self, kind: &str, name: &str) -> bool {
        System {
            scratch: Path::new("/"),
        }
        .acl_exempt(kind, name)
    }
}

// ---------------------------------------------------------------- Windows
// The rules read SDDL text; they are pure, so they run on every platform.

const ME: &str = "S-1-5-21-1-2-3-1001";
const OTHER: &str = "S-1-5-21-1-2-3-1002";

/// `C:\` on a stock Windows 11 (icacls: Authenticated Users `(AD)` and
/// `(OI)(CI)(IO)(M)`, Users read and run, the creator owner's inherit-only
/// full control).
const C_ROOT: &str = "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICIIO;GA;;;CO)(A;OICI;0x1200a9;;;BU)(A;;0x4;;;AU)(A;OICIIO;0x1301bf;;;AU)";
/// `C:\Users`.
const C_USERS: &str = "D:PAI(A;OICIIO;GA;;;CO)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)(A;;0x1200a9;;;WD)(A;OICIIO;GXGR;;;WD)";
/// `C:\Users\alex`.
const C_ALEX: &str = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1-2-3-1001)";
/// A folder alex made inside it (inherits alex's list).
const C_ALEX_PINNED: &str =
    "D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;S-1-5-21-1-2-3-1001)";
/// A folder made directly in `C:\` (what `C:\hermes-pinned` inherits).
const C_PINNED: &str = "D:AI(A;OICIID;FA;;;BA)(A;OICIID;FA;;;SY)(A;OICIIOID;GA;;;CO)(A;OICIID;0x1200a9;;;BU)(A;OICIID;0x1301bf;;;AU)";

#[test]
fn windows_the_usual_place_in_the_user_folder_passes() {
    // C:\ -> C:\Users -> C:\Users\alex -> C:\Users\alex\hermes-pinned
    assert_eq!(win::replaceable(C_ROOT, C_USERS, ME), None);
    assert_eq!(win::replaceable(C_USERS, C_ALEX, ME), None);
    assert_eq!(win::replaceable(C_ALEX, C_ALEX_PINNED, ME), None);
    assert_eq!(win::leaf(C_ALEX_PINNED, ME, true), None);
    assert_eq!(win::leaf(C_ALEX_PINNED, ME, false), None);
}

#[test]
fn windows_a_folder_made_in_c_root_is_anyone_s() {
    // Its own list gives Authenticated Users Modify (delete included).
    assert_eq!(
        win::replaceable(C_ROOT, C_PINNED, ME),
        Some(Problem::Anyone)
    );
    assert_eq!(win::leaf(C_PINNED, ME, true), Some(Problem::Anyone));
}

#[test]
fn windows_creating_entries_in_c_root_does_not_count() {
    // `(AD)` and the inherit-only Modify of `C:\` grant nothing that
    // replaces `C:\Users`.
    assert_eq!(
        win::others_hold(C_ROOT, ME, win::REPLACE_CHILD, Applies::OnSelf),
        None
    );
    // The full rule would refuse it: that is why folders above use the
    // narrow one.
    assert_eq!(
        win::others_hold(C_ROOT, ME, win::WRITE, Applies::SelfAndChildren),
        Some(Problem::Anyone)
    );
}

#[test]
fn windows_each_right_that_replaces_counts_on_its_own() {
    let parent = |r: &str| format!("D:(A;;FA;;;SY)(A;;{r};;;{OTHER})");
    let entry = |r: &str| format!("D:(A;;FA;;;SY)(A;;{r};;;{OTHER})");
    let clean = "D:(A;;FA;;;SY)";
    // On the folder: delete a child, change its rights, change its owner,
    // all rights; as letters and as a mask.
    for r in ["DT", "0x40", "WD", "0x40000", "WO", "0x80000", "GA", "FA"] {
        assert_eq!(
            win::replaceable(&parent(r), clean, ME),
            Some(Problem::Group),
            "folder right {r}"
        );
    }
    // On the entry: delete it, change its rights or owner, all rights.
    for r in ["SD", "0x10000", "WD", "WO", "GA", "FA"] {
        assert_eq!(
            win::replaceable(clean, &entry(r), ME),
            Some(Problem::Group),
            "entry right {r}"
        );
    }
    // Writing into or creating in a folder does not replace an entry.
    for r in ["FW", "GW", "0x2", "0x4", "LC", "CC", "RPWP"] {
        assert_eq!(
            win::replaceable(&parent(r), &entry(r), ME),
            None,
            "right {r}"
        );
    }
    // The full rule counts every write right.
    for r in ["FW", "GW", "0x2", "0x4", "SD", "WD", "WO", "GA"] {
        assert_eq!(win::leaf(&entry(r), ME, false), Some(Problem::Group), "{r}");
    }
}

#[test]
fn windows_everyone_like_accounts_are_anyone_and_trusted_ones_pass() {
    for sid in [
        "WD",
        "AU",
        "BU",
        "S-1-1-0",
        "S-1-5-11",
        "S-1-5-32-545",
        "IU",
    ] {
        let d = format!("D:(A;;SD;;;{sid})");
        assert_eq!(
            win::replaceable("D:(A;;FA;;;SY)", &d, ME),
            Some(Problem::Anyone),
            "{sid}"
        );
    }
    for sid in [
        "SY",
        "BA",
        "S-1-5-18",
        "S-1-5-32-544",
        win::TRUSTED_INSTALLER,
        ME,
    ] {
        let d = format!("D:(A;;FA;;;{sid})");
        assert_eq!(win::leaf(&d, ME, true), None, "{sid}");
    }
    assert!(win::owner_ok(ME, ME));
    assert!(win::owner_ok(win::TRUSTED_INSTALLER, ME));
    assert!(!win::owner_ok(OTHER, ME));
}

#[test]
fn windows_an_access_list_that_cannot_be_read_never_counts_as_safe() {
    for bad in [
        "",                    // no DACL
        "O:BAG:SY",            // no DACL either
        "D:",                  // no entries
        "D:(A;;FA;;;SY",       // cut short
        "D:(A;;FA;;;SY)junk",  // not an entry after it
        "D:X(A;;FA;;;SY)",     // an unknown flag
        "D:(OA;;FA;;;SY)",     // an object entry
        "D:(XA;;FA;;;SY;(x))", // a conditional entry
        "D:(A;;FA)",           // too few fields
        "D:(A;;ZZ;;;SY)",      // unknown rights
        "D:(A;;;;;SY)",        // no rights
        "D:(A;;FA;;;)",        // no account
    ] {
        assert_eq!(
            win::others_hold(bad, ME, win::WRITE, Applies::OnSelf),
            Some(Problem::CannotTell),
            "{bad:?}"
        );
    }
    // A null DACL gives everyone everything.
    assert_eq!(
        win::others_hold("D:NO_ACCESS_CONTROL", ME, win::WRITE, Applies::OnSelf),
        Some(Problem::Anyone)
    );
    // An unknown account is another account, never a trusted one.
    assert_eq!(
        win::leaf("D:(A;;FA;;;S-1-5-21-9-9-9-1500)", ME, false),
        Some(Problem::Group)
    );
    // A protected list (`P`) is read like any other.
    assert_eq!(win::leaf("D:PAI(A;;FA;;;SY)", ME, true), None);
    // Deny entries grant nothing; an inherit-only entry counts for a
    // folder's contents, not for the entry itself.
    assert_eq!(win::leaf("D:(D;;FA;;;WD)(A;;FA;;;SY)", ME, true), None);
    let io = format!("D:(A;OICIIO;FA;;;{OTHER})");
    assert_eq!(
        win::others_hold(&io, ME, win::REPLACE_SELF, Applies::OnSelf),
        None
    );
    assert_eq!(win::leaf(&io, ME, true), Some(Problem::Group));
}

/// An entry that can't be read never hides a worse one, in either order.
#[test]
fn windows_an_unreadable_entry_never_hides_a_worse_one() {
    for d in [
        "D:(A;;ZZ;;;SY)(A;;FA;;;WD)",
        "D:(A;;FA;;;WD)(A;;ZZ;;;SY)",
        "D:(XA;;FA;;;SY;(x))(A;;SD;;;AU)",
        "D:(A;;SD;;;AU)(OA;;FA;;;SY)",
        "D:(A;;FA;;;WD)junk",
        "D:(A;;FA;;;WD)(A;;FA",
    ] {
        assert_eq!(
            win::others_hold(d, ME, win::WRITE, Applies::OnSelf),
            Some(Problem::Anyone),
            "{d}"
        );
    }
    let other = format!("D:(A;;ZZ;;;SY)(A;;FA;;;{OTHER})");
    assert_eq!(
        win::others_hold(&other, ME, win::WRITE, Applies::OnSelf),
        Some(Problem::Group)
    );
    // The two lists of the narrow rule: the worse wins.
    assert_eq!(
        win::replaceable("D:(A;;ZZ;;;SY)", &format!("D:(A;;SD;;;{OTHER})"), ME),
        Some(Problem::Group)
    );
}

#[test]
fn windows_rights_masks_are_read_exactly() {
    assert_eq!(win::rights_mask("FA"), Some(0x1F_01FF));
    assert_eq!(
        win::rights_mask("SDWDWO"),
        Some(0x1_0000 | 0x4_0000 | 0x8_0000)
    );
    assert_eq!(win::rights_mask("0x1301bf"), Some(0x13_01BF));
    assert_eq!(win::rights_mask("0xZZ"), None);
    assert_eq!(win::rights_mask("FAX"), None);
    assert_eq!(win::rights_mask("QQ"), None);
    // Modify includes delete; read-and-run does not.
    assert_ne!(win::rights_mask("0x1301bf").unwrap() & win::REPLACE_SELF, 0);
    assert_eq!(win::rights_mask("0x1200a9").unwrap() & win::REPLACE_SELF, 0);
}

// ---------------------------------------------------------------- parsers

#[test]
fn a_finder_s_paths_are_read_with_python_s_escapes() {
    use super::python::{imported, quoted};
    assert_eq!(
        // As setuptools writes it (`repr`): each backslash doubled.
        quoted(r"MAPPING = {'agent': 'C:\\Users\\alex\\ws\\agent', 'x': '/a/b'}"),
        vec!["agent", r"C:\Users\alex\ws\agent", "x", "/a/b"]
    );
    // Any other escape: the string is skipped.
    assert_eq!(quoted(r"'a\nb' 'ok'"), vec!["ok".to_owned()]);
    assert_eq!(
        imported("import __editable___x_finder; __editable___x_finder.install()"),
        vec!["__editable___x_finder"]
    );
    assert_eq!(imported("import a, b.c as d"), vec!["a", "b"]);
    assert_eq!(imported("import os;"), vec!["os"]);
}

#[cfg(unix)]
#[test]
fn linux_access_lists_are_read_by_their_entries() {
    use super::unix::acl_writers;
    let entry = |tag: u16, perm: u16, id: u32| {
        let mut v = tag.to_le_bytes().to_vec();
        v.extend(perm.to_le_bytes());
        v.extend(id.to_le_bytes());
        v
    };
    let list = |entries: &[Vec<u8>]| {
        let mut v = 2u32.to_le_bytes().to_vec();
        for e in entries {
            v.extend(e);
        }
        v
    };
    let base = [
        entry(0x01, 7, u32::MAX),
        entry(0x04, 5, u32::MAX),
        entry(0x20, 5, u32::MAX),
    ];
    let only_me = |_gid: u32| Some(true);
    let others = |_gid: u32| Some(false);
    // A minimal list: nobody else.
    assert_eq!(acl_writers(&list(&base), 501, &only_me), None);
    // Another user may write (mask lets it).
    let mut l = base.to_vec();
    l.push(entry(0x02, 7, 502));
    l.push(entry(0x10, 7, u32::MAX));
    assert_eq!(acl_writers(&list(&l), 501, &only_me), Some(Problem::Group));
    // ...unless the mask takes write away.
    let mut l = base.to_vec();
    l.push(entry(0x02, 7, 502));
    l.push(entry(0x10, 5, u32::MAX));
    assert_eq!(acl_writers(&list(&l), 501, &only_me), None);
    // A named group: judged by its members.
    let mut l = base.to_vec();
    l.push(entry(0x08, 6, 1000));
    l.push(entry(0x10, 7, u32::MAX));
    assert_eq!(acl_writers(&list(&l), 501, &only_me), None);
    assert_eq!(acl_writers(&list(&l), 501, &others), Some(Problem::Group));
    assert_eq!(
        acl_writers(&list(&l), 501, &|_| None),
        Some(Problem::CannotTell)
    );
    // Not a list we can read.
    assert_eq!(
        acl_writers(&[1, 0, 0, 0], 501, &only_me),
        Some(Problem::CannotTell)
    );
    assert_eq!(
        acl_writers(&[2, 0, 0, 0, 1], 501, &only_me),
        Some(Problem::CannotTell)
    );
}

#[test]
fn windows_inherit_only_is_read_as_a_flag() {
    // `IO` is a flag; an `OI` followed by `CI` does not make one.
    let d = format!("D:(A;OICI;SD;;;{OTHER})");
    assert_eq!(
        win::others_hold(&d, ME, win::REPLACE_SELF, Applies::OnSelf),
        Some(Problem::Group)
    );
    let d = format!("D:(A;CIIO;SD;;;{OTHER})");
    assert_eq!(
        win::others_hold(&d, ME, win::REPLACE_SELF, Applies::OnSelf),
        None
    );
    let d = format!("D:(A;OIC;SD;;;{OTHER})");
    assert_eq!(
        win::others_hold(&d, ME, win::REPLACE_SELF, Applies::OnSelf),
        Some(Problem::CannotTell)
    );
}

// ---------------------------------------------------------------- macOS lists

/// `ls -lde` text: the entry's line, then its list.
fn ls(lines: &[&str]) -> String {
    let mut s = "drwxr-xr-x@ 4 alex  staff  128 Dec 11 01:59 /x/a\n".to_owned();
    for l in lines {
        s.push_str(l);
        s.push('\n');
    }
    s
}

#[test]
fn macos_lists_count_only_what_lets_others_change_an_entry() {
    // This user (alex), root and the group admin, as the host resolves
    // them by id.
    let ok = |kind: &str, name: &str| {
        matches!((kind, name), ("user", "alex" | "root") | ("group", "admin"))
    };
    let judge = |text: &str, _me: &str| super::macos_acl::judge(text, &ok);
    // A Mac home folder: deny entries only.
    assert_eq!(
        judge(
            &ls(&[
                " 0: user:ci-user deny list,search,readattr,readextattr,readsecurity",
                " 1: group:everyone deny delete",
            ]),
            "alex"
        ),
        None
    );
    // No list at all.
    assert_eq!(judge(&ls(&[]), "alex"), None);
    // Another account may write, add or delete: another account.
    for r in [
        "write",
        "append",
        "delete",
        "delete_child",
        "add_file",
        "add_subdirectory",
        "writeattr",
        "writeextattr",
        "writesecurity",
        "chown",
    ] {
        let l = format!(" 0: user:bob allow {r}");
        assert_eq!(judge(&ls(&[&l]), "alex"), Some(Problem::Group), "{r}");
        let l = format!(" 0: group:staff inherited allow read,{r},file_inherit");
        assert_eq!(judge(&ls(&[&l]), "alex"), Some(Problem::Group), "{r}");
    }
    // Everyone: anyone.
    assert_eq!(
        judge(
            &ls(&[" 0: group:everyone allow add_file,add_subdirectory"]),
            "alex"
        ),
        Some(Problem::Anyone)
    );
    // Reading, or this user, root and admin: nothing.
    for l in [
        " 0: user:bob allow read,list,search,readattr,readextattr,readsecurity,execute",
        " 0: user:alex allow write,delete",
        " 0: user:root allow write",
        " 0: group:admin allow write",
        " 0: user:bob deny write,delete,chown",
    ] {
        assert_eq!(judge(&ls(&[l]), "alex"), None, "{l}");
    }
    // A group that only calls itself admin (not gid 80 here): counted.
    let none = |_: &str, _: &str| false;
    assert_eq!(
        super::macos_acl::judge(&ls(&[" 0: group:admin allow write"]), &none),
        Some(Problem::Group)
    );
    // A line that can't be read never hides a worse one, in either order;
    // another account still beats "can't tell".
    for lines in [
        [" 0: user:bob allow fly", " 1: group:everyone allow write"],
        [" 0: group:everyone allow write", " 1: user:bob allow fly"],
        ["garbage", " 1: group:everyone allow delete"],
        [" 0: group:everyone allow delete", "garbage"],
    ] {
        assert_eq!(
            judge(&ls(&lines), "alex"),
            Some(Problem::Anyone),
            "{lines:?}"
        );
    }
    for lines in [
        ["garbage", " 1: user:bob allow write"],
        [" 0: user:bob allow write", "garbage"],
    ] {
        assert_eq!(
            judge(&ls(&lines), "alex"),
            Some(Problem::Group),
            "{lines:?}"
        );
    }
    // An unknown right beside a changing one for everyone: anyone.
    assert_eq!(
        judge(&ls(&[" 0: group:everyone allow fly,write"]), "alex"),
        Some(Problem::Anyone)
    );
    // What can't be read: cannot tell.
    for l in [
        " 0: user:bob allow fly",
        " 0: user:bob permit write",
        " 0: bob allow write",
        " x: user:bob allow write",
        " 0: user:bob allow",
        "something else",
        " 0: user:bob smith allow write",
    ] {
        assert_eq!(judge(&ls(&[l]), "alex"), Some(Problem::CannotTell), "{l}");
    }
}

/// The cut-off pieces of a run that was stopped or said too much (#1346):
/// a name not ended by its NUL, and the last block of `ls`, are dropped;
/// "not all" stays.
#[cfg(unix)]
#[test]
fn what_may_be_cut_is_dropped() {
    use super::macos_acl::{blocks_of, names_of};
    assert_eq!(
        names_of(b"/a/one\0/a/two\0/a/thr"),
        vec![PathBuf::from("/a/one"), PathBuf::from("/a/two")]
    );
    assert_eq!(names_of(b"/a/one\0"), vec![PathBuf::from("/a/one")]);
    assert_eq!(names_of(b"/a/half").len(), 0);
    let batch = [PathBuf::from("/a/one"), PathBuf::from("/a/two")];
    let text = "-rw-r--r-- 1 alex staff 0 Dec 11 /a/one\n 0: group:everyone allow write\n-rw-r--r-- 1 alex staff 0 Dec 11 /a/two\n 0: user:bob allow wr";
    // Cut: the last block (two's, which may be cut) is dropped.
    let mut out = Vec::new();
    assert!(!blocks_of(
        text,
        &batch,
        false,
        false,
        &mut out,
        &mut HashSet::new()
    ));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, batch[0]);
    // Ended by itself: both blocks are whole and kept (an unknown right in
    // the second is the judge's to read).
    let mut out = Vec::new();
    assert!(blocks_of(
        text,
        &batch,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
    assert_eq!(out.len(), 2);
    // A path kept from an earlier batch is not kept again: not all.
    let mut out = Vec::new();
    let mut kept: HashSet<PathBuf> = HashSet::from([batch[0].clone()]);
    assert!(!blocks_of(text, &batch, true, true, &mut out, &mut kept));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0, batch[1]);
    // A list before any entry line, or a block that fits two names: not all.
    let mut out = Vec::new();
    assert!(!blocks_of(
        " 0: user:bob allow write\n",
        &batch,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
    let twins = [PathBuf::from("/a/x"), PathBuf::from("/a/ x")];
    let mut out = Vec::new();
    assert!(!blocks_of(
        "-rw-r--r-- 1 alex staff 0 Dec 11 /a/ x\n",
        &twins,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
}

/// Odd names in `ls`'s answer (#1358, last round). A name with a line
/// break splits its line: the piece after the break is a block of no path
/// asked for, so the batch is "not all read" ("can't tell"), never read as
/// another entry's. A name that is not valid UTF-8 is matched as text with
/// each bad byte replaced, on both sides: on its own it is its own; two
/// names that differ only there can't be told apart, so neither is used
/// ("can't tell").
#[cfg(unix)]
#[test]
fn odd_names_are_never_read_as_another_entry() {
    use super::macos_acl::blocks_of;
    use std::os::unix::ffi::OsStrExt as _;
    let line = |name: &[u8]| {
        let mut b = b"-rw-r--r-- 1 alex staff 0 Dec 11 ".to_vec();
        b.extend_from_slice(name);
        b.extend_from_slice(b"\n 0: group:everyone allow write\n");
        b
    };
    let path = |b: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(b));
    // A line break in the name.
    let broken = [path(b"/d/a\nb")];
    let text = String::from_utf8_lossy(&line(b"/d/a\nb")).into_owned();
    let mut out = Vec::new();
    assert!(!blocks_of(
        &text,
        &broken,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
    assert_eq!(out.len(), 0);
    // ... also when the part before the break is a path asked for: the
    // break leaves a block of no path, so the batch is not all read.
    let both = [path(b"/d/a"), path(b"/d/a\nb")];
    let mut out = Vec::new();
    assert!(!blocks_of(
        &text,
        &both,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
    // Not valid UTF-8, on its own: read as its own.
    let one = [path(b"/d/x\xff")];
    let text = String::from_utf8_lossy(&line(b"/d/x\xff")).into_owned();
    let mut out = Vec::new();
    assert!(blocks_of(
        &text,
        &one,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
    assert_eq!(out[0].0, one[0]);
    // Two that differ only in a bad byte: neither is used.
    let two = [path(b"/d/x\xff"), path(b"/d/x\xfe")];
    let mut both_lines = line(b"/d/x\xff");
    both_lines.extend(line(b"/d/x\xfe"));
    let text = String::from_utf8_lossy(&both_lines).into_owned();
    let mut out = Vec::new();
    assert!(!blocks_of(
        &text,
        &two,
        true,
        true,
        &mut out,
        &mut HashSet::new()
    ));
    assert_eq!(out.len(), 0);
}

// ---------------------------------------------------------------- findings

#[test]
fn a_finding_names_no_path_in_its_text() {
    let f = Finding {
        problem: Problem::Anyone,
        role: Role::InstallFolder,
        path: PathBuf::from("/Users/alex/secret-folder"),
    };
    let s = f.to_string();
    assert!(s.starts_with("program_anyone_can_change"), "{s}");
    assert!(!s.contains("secret-folder") && !s.contains("alex"), "{s}");
}

#[test]
fn hard_and_grey_findings_are_treated_as_section_6_says() {
    let r = |p: Problem| Report {
        findings: vec![Finding {
            problem: p,
            role: Role::Program,
            path: PathBuf::new(),
        }],
        checked_roots: Vec::new(),
        ..Report::default()
    };
    for p in [Problem::Anyone, Problem::OtherAccount] {
        assert_eq!(p.severity(), Severity::Hard);
        assert!(!r(p).allows_running() && !r(p).allows_new(), "{p:?}");
    }
    for p in [Problem::Group, Problem::CannotTell, Problem::Unfinished] {
        assert_eq!(p.severity(), Severity::Grey);
        assert_eq!(r(p).allows_running(), !GREY_REFUSED, "{p:?}");
        assert!(!r(p).allows_new(), "{p:?}");
    }
    assert!(Report::default().allows_running() && Report::default().allows_new());
}

/// Section 6 with an unfinished check: running and unfinished goes on
/// with a warning; running, unfinished and with a hard finding is refused;
/// new and unfinished is refused; once `GREY_REFUSED`, all are refused.
#[test]
fn an_unfinished_check_is_grey_for_a_running_setup() {
    let f = |p: Problem| Finding {
        problem: p,
        role: Role::Environment,
        path: PathBuf::new(),
    };
    let mut unfinished = Report {
        findings: vec![f(Problem::Unfinished)],
        checked_roots: Vec::new(),
        ..Report::default()
    };
    unfinished.sort();
    assert!(unfinished.allows_running_when(false));
    assert!(!unfinished.allows_running_when(true));
    assert!(!unfinished.allows_new());
    let mut both = Report {
        findings: vec![f(Problem::Unfinished), f(Problem::Anyone)],
        checked_roots: Vec::new(),
        ..Report::default()
    };
    both.sort();
    assert_eq!(both.worst().unwrap().problem, Problem::Anyone);
    assert!(!both.allows_running_when(false) && !both.allows_running_when(true));
    assert!(!both.allows_new());
    assert_eq!(unfinished.allows_running(), !GREY_REFUSED);
}

#[test]
fn the_grey_period_ends_at_a_release_given_as_x_y_z() {
    let parts: Vec<&str> = GREY_REFUSED_FROM.split('.').collect();
    assert_eq!(parts.len(), 3, "{GREY_REFUSED_FROM}");
    assert!(parts.iter().all(|p| p.parse::<u32>().is_ok()));
}

// ---------------------------------------------------------------- the search

#[test]
fn the_search_looks_in_order_once_each_and_at_most_max() {
    let d = tempfile::tempdir().unwrap();
    let mk = |sub: &str| {
        let dir = d.path().join(sub);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(if cfg!(windows) {
            "hermes.exe"
        } else {
            "hermes"
        });
        std::fs::write(&p, "x").unwrap();
        (dir, p)
    };
    let (a, pa) = mk("a");
    let (b, pb) = mk("b");
    let (c, pc) = mk("c");
    let path = std::env::join_paths([&b, &a]).unwrap();
    // configured first, then the first on PATH, then the folders; `a`
    // again (through the folders) is not repeated.
    let found = search(
        "hermes",
        Some(&pc),
        Some(&path),
        Path::new("hermes"),
        &[a.clone(), c.clone(), d.path().join("missing")],
        5,
    );
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
    let got: Vec<PathBuf> = found.iter().map(|p| canon(p)).collect();
    assert_eq!(got, vec![canon(&pc), canon(&pb), canon(&pa)]);
    let capped = search(
        "hermes",
        Some(&pc),
        Some(&path),
        Path::new("hermes"),
        &[a],
        2,
    );
    assert_eq!(capped.len(), 2);
}

// ---------------------------------------------------------------- Unix

#[cfg(unix)]
mod unix_rules {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use super::super::unix::{MACOS_ADMIN_GID, judge_as, local_only, only_member};
    use super::super::*;
    use super::Fake;

    const ME: u32 = 501;

    #[test]
    fn owners_and_modes() {
        let f = Fake::default();
        let j = |uid, gid, mode, dir, mac| judge_as(uid, gid, mode, dir, ME, mac, &f);
        assert_eq!(j(ME, 20, 0o755, true, true), None);
        assert_eq!(j(0, 0, 0o755, true, true), None);
        assert_eq!(j(502, 20, 0o755, true, true), Some(Problem::OtherAccount));
        assert_eq!(j(ME, 20, 0o757, true, true), Some(Problem::Anyone));
        assert_eq!(j(ME, 20, 0o646, false, false), Some(Problem::Anyone));
        // /tmp: root's, sticky, writable by all.
        assert_eq!(j(0, 0, 0o1777, true, true), None);
        // Sticky but not root's: still anyone's.
        assert_eq!(j(ME, 20, 0o1777, true, true), Some(Problem::Anyone));
        // A file in such a folder, or the checked folder itself: no
        // exemption (others could have added it).
        assert_eq!(j(0, 0, 0o1777, false, true), Some(Problem::Anyone));
        // Homebrew's /opt/homebrew/bin: the user's, admin may write.
        assert_eq!(j(ME, MACOS_ADMIN_GID, 0o775, true, true), None);
        // Another macOS group (staff) may write: refused, wheel included.
        assert_eq!(j(ME, 20, 0o775, true, true), Some(Problem::Group));
        assert_eq!(j(0, 0, 0o775, true, true), Some(Problem::Group));
    }

    #[test]
    fn linux_groups_are_judged_by_their_members() {
        let j = |group: Option<bool>| {
            let f = Fake {
                group,
                ..Fake::default()
            };
            judge_as(ME, 1000, 0o775, true, ME, false, &f)
        };
        assert_eq!(j(Some(true)), None);
        assert_eq!(j(Some(false)), Some(Problem::Group));
        assert_eq!(j(None), Some(Problem::CannotTell));
    }

    #[test]
    fn group_members_are_read_from_the_lists_and_not_guessed() {
        let passwd = "root:x:0:0::/root:/bin/sh\nalex:x:1000:1000::/home/alex:/bin/sh\nbob:x:1001:1001::/home/bob:/bin/sh\neve:x:1002:1000::/home/eve:/bin/sh\n";
        // alex's own group, named alex: nobody else's.
        assert!(only_member("alex", &[], passwd, 1001 + 5));
        assert!(only_member("alex", &["alex".into()], passwd, 1001 + 5));
        // Another member in the list.
        assert!(!only_member("alex", &["bob".into()], passwd, 2000));
        // Someone else has it as their main group (eve in 1000).
        assert!(!only_member("alex", &[], passwd, 1000));
        assert!(only_member("bob", &[], passwd, 1001));
    }

    #[test]
    fn only_local_user_lists_are_complete() {
        assert!(local_only(""));
        assert!(local_only(
            "passwd: files\ngroup: files systemd\nhosts: files dns\n"
        ));
        assert!(local_only(
            "passwd: files [SUCCESS=merge] systemd\ngroup: files\n"
        ));
        for remote in ["sss", "ldap", "nis", "winbind", "compat"] {
            assert!(
                !local_only(&format!("passwd: files\ngroup: files {remote}\n")),
                "{remote}"
            );
        }
        assert!(local_only("# group: ldap\npasswd: files\n"));
    }

    /// A folder of the test's own, `0700`, inside the system's temporary
    /// folder (whose chain the system keeps closed).
    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn mode(p: &Path, m: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// A virtual environment as uv makes it: `bin/hermes` (a script whose
    /// `#!` names the environment's python), `bin/python` a link to the
    /// base interpreter, `pyvenv.cfg`, and `site-packages`.
    struct Venv {
        root: PathBuf,
        launcher: PathBuf,
        site: PathBuf,
    }

    fn venv(at: &Path, base: &Path) -> Venv {
        let root = at.join("venv");
        let base_bin = base.join("bin");
        write(&base_bin.join("python3"), "#!/bin/sh\n");
        mode(&base_bin.join("python3"), 0o755);
        write(
            &root.join("pyvenv.cfg"),
            &format!("home = {}\nversion_info = 3.12\n", base_bin.display()),
        );
        std::os::unix::fs::symlink(base_bin.join("python3"), root.join("bin").join("python"))
            .or_else(|_| {
                std::fs::create_dir_all(root.join("bin"))?;
                std::os::unix::fs::symlink(
                    base_bin.join("python3"),
                    root.join("bin").join("python"),
                )
            })
            .unwrap();
        let launcher = root.join("bin").join("hermes");
        write(
            &launcher,
            &format!(
                "#!{}\nimport sys\n",
                root.join("bin").join("python").display()
            ),
        );
        mode(&launcher, 0o755);
        let site = root.join("lib").join("python3.12").join("site-packages");
        std::fs::create_dir_all(&site).unwrap();
        write(&site.join("hermes_agent").join("__init__.py"), "");
        Venv {
            root,
            launcher,
            site,
        }
    }

    fn check(bin: &Path) -> Report {
        check_program_with(bin, Kind::PythonLauncher, &Fake::default())
    }

    fn problems(r: &Report) -> Vec<(Problem, Role)> {
        r.findings.iter().map(|f| (f.problem, f.role)).collect()
    }

    #[test]
    fn a_normal_venv_in_the_user_folder_passes() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        // An editable install's source folder, by a plain `.pth` line.
        let src = d.path().join("hermes-src");
        write(&src.join("hermes_cli").join("main.py"), "");
        write(
            &v.site.join("_hermes_agent.pth"),
            &format!("{}\n", src.display()),
        );
        let r = check(&v.launcher);
        assert!(r.allows_new(), "{:?}", r.findings);
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
        assert!(
            r.checked_roots.contains(&canon(&v.root)),
            "{:?}",
            r.checked_roots
        );
        assert!(
            r.checked_roots.contains(&canon(&src)),
            "{:?}",
            r.checked_roots
        );
        // A link to it (as `~/.local/bin/hermes`) is the same program.
        let bin = d.path().join("local-bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&v.launcher, bin.join("hermes")).unwrap();
        assert!(check(&bin.join("hermes")).allows_new());
    }

    #[test]
    fn the_install_folder_is_found_before_the_run_from_an_editable_finder() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let ws = d.path().join("workspace");
        write(&ws.join("agent").join("__init__.py"), "");
        write(&ws.join("cli.py"), "");
        // setuptools' editable finder: the `.pth` is an `import` line.
        write(
            &v.site.join("__editable__.hermes_agent-0.0.0.pth"),
            "import __editable___hermes_agent_0_0_0_finder; __editable___hermes_agent_0_0_0_finder.install()",
        );
        write(
            &v.site.join("__editable___hermes_agent_0_0_0_finder.py"),
            &format!(
                "import sys\nMAPPING: dict[str, str] = {{'agent': '{}', 'cli': '{}'}}\nNAMESPACES: dict[str, list[str]] = {{}}\n",
                ws.join("agent").display(),
                ws.join("cli.py").display()
            ),
        );
        let r = check(&v.launcher);
        assert!(r.allows_new(), "{:?}", r.findings);
        let canon = std::fs::canonicalize(&ws).unwrap();
        assert!(r.checked_roots.contains(&canon), "{:?}", r.checked_roots);
        // Something anyone can write in it is found before anything runs.
        mode(&ws.join("cli.py"), 0o666);
        let r = check(&v.launcher);
        assert_eq!(problems(&r)[0], (Problem::Anyone, Role::InstallFolder));
    }

    #[test]
    fn a_pth_import_line_is_never_followed() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let open = d.path().join("open");
        write(&open.join("x.py"), "");
        mode(&open, 0o777);
        // Only as code: `import` lines are skipped.
        write(
            &v.site.join("evil.pth"),
            &format!("import sys; sys.path.append('{}')\n", open.display()),
        );
        let r = check(&v.launcher);
        assert!(r.allows_new(), "{:?}", r.findings);
        // As a plain line it is checked, and refused.
        write(&v.site.join("plain.pth"), &format!("{}\n", open.display()));
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
    }

    /// uv makes every environment with a `.lock` file open to all (seen on
    /// a real Hermes): a healthy install, not refused, whatever another
    /// account writes into it (else anyone could stop sharing). Only a
    /// regular file of that name directly in the environment's folder: one
    /// deeper, a link, a folder or any other name is refused.
    #[test]
    fn uv_s_lock_file_is_not_a_finding() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        write(&v.root.join(".lock"), "");
        mode(&v.root.join(".lock"), 0o666);
        assert!(check(&v.launcher).allows_new());
        // Another account wrote into it: still not a finding.
        write(&v.root.join(".lock"), "anything");
        assert!(check(&v.launcher).allows_new());
        // A link of that name, to a file anyone can write: refused.
        std::fs::remove_file(v.root.join(".lock")).unwrap();
        let open = d.path().join("open-file");
        write(&open, "");
        mode(&open, 0o666);
        std::os::unix::fs::symlink(&open, v.root.join(".lock")).unwrap();
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        std::fs::remove_file(v.root.join(".lock")).unwrap();
        write(&v.root.join(".lock"), "");
        mode(&v.root.join(".lock"), 0o666);
        write(&v.site.join(".lock"), "");
        mode(&v.site.join(".lock"), 0o666);
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        std::fs::remove_file(v.site.join(".lock")).unwrap();
        assert!(check(&v.launcher).allows_new());
        write(&v.root.join("lock.py"), "");
        mode(&v.root.join("lock.py"), 0o666);
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        std::fs::remove_file(v.root.join("lock.py")).unwrap();
        std::fs::remove_file(v.root.join(".lock")).unwrap();
        std::fs::create_dir_all(v.root.join(".lock")).unwrap();
        mode(&v.root.join(".lock"), 0o777);
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
    }

    #[test]
    fn what_another_account_could_change_is_found() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        // The launcher's own folder open to all.
        mode(&v.root.join("bin"), 0o777);
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        mode(&v.root.join("bin"), 0o755);
        // A file deep in site-packages open to all.
        let deep = v.site.join("hermes_agent").join("__init__.py");
        mode(&deep, 0o666);
        assert_eq!(
            problems(&check(&v.launcher))[0],
            (Problem::Anyone, Role::Environment)
        );
        mode(&deep, 0o644);
        // The base interpreter's folder open to all.
        mode(&d.path().join("python").join("bin"), 0o777);
        let p = problems(&check(&v.launcher));
        assert_eq!(p[0].0, Problem::Anyone, "{p:?}");
    }

    #[test]
    fn links_in_the_walk_are_followed_with_the_same_check() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let outside = d.path().join("outside");
        write(&outside.join("mod.py"), "");
        std::os::unix::fs::symlink(&outside, v.site.join("linked")).unwrap();
        assert!(check(&v.launcher).allows_new());
        // The folder the link leads to is walked: a file in it open to all.
        mode(&outside.join("mod.py"), 0o666);
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        mode(&outside.join("mod.py"), 0o644);
        // A link through a folder open to all, to a closed one.
        let open = d.path().join("open");
        std::fs::create_dir_all(&open).unwrap();
        std::os::unix::fs::symlink(&outside, open.join("hop")).unwrap();
        mode(&open, 0o777);
        std::os::unix::fs::symlink(open.join("hop"), v.site.join("via")).unwrap();
        assert_eq!(
            problems(&check(&v.launcher))[0],
            (Problem::Anyone, Role::Link)
        );
    }

    #[test]
    fn a_link_loop_ends_and_cannot_be_told() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        std::os::unix::fs::symlink(v.site.join("b"), v.site.join("a")).unwrap();
        std::os::unix::fs::symlink(v.site.join("a"), v.site.join("b")).unwrap();
        let r = check(&v.launcher);
        assert_eq!(problems(&r)[0].0, Problem::CannotTell);
        assert!(resolve_traced(&v.site.join("a")).is_err());
    }

    #[test]
    fn a_dangling_link_is_judged_by_where_its_target_would_be() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        // Into a folder of the user's: only they could create it.
        std::os::unix::fs::symlink(d.path().join("mine").join("gone"), v.site.join("x")).unwrap();
        std::fs::create_dir_all(d.path().join("mine")).unwrap();
        assert!(check(&v.launcher).allows_new());
        // Into a folder open to all: anyone could put code there.
        let open = d.path().join("open");
        std::fs::create_dir_all(&open).unwrap();
        mode(&open, 0o777);
        std::os::unix::fs::symlink(open.join("later.py"), v.site.join("y")).unwrap();
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
    }

    /// A walk past its bounds is unfinished: a new find is refused, a
    /// running setup is warned (refused once `GREY_REFUSED`), and a hard
    /// finding made before it stopped still refuses.
    #[test]
    fn the_walk_stops_at_its_bounds_and_cannot_tell() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        for i in 0..50 {
            write(&v.site.join(format!("m{i}.py")), "");
        }
        let r = check_program_limited(
            &v.launcher,
            Kind::PythonLauncher,
            &Fake::default(),
            10,
            Duration::from_secs(60),
        );
        assert_eq!(problems(&r)[0].0, Problem::Unfinished);
        assert!(!r.allows_new());
        assert_eq!(r.allows_running(), !GREY_REFUSED);
        // A world-writable file met before the bound: refused all the same.
        let early = d.path().join("early");
        let v2 = venv(&early, &d.path().join("python"));
        mode(&v2.root.join("pyvenv.cfg"), 0o666);
        for i in 0..50 {
            write(&v2.site.join(format!("m{i}.py")), "");
        }
        let r = check_program_limited(
            &v2.launcher,
            Kind::PythonLauncher,
            &Fake::default(),
            10,
            Duration::from_secs(60),
        );
        let p = problems(&r);
        assert_eq!(p[0].0, Problem::Anyone, "{p:?}");
        assert!(p.iter().any(|(x, _)| *x == Problem::Unfinished), "{p:?}");
        assert!(!r.allows_running() && !r.allows_new());
        let r = check_program_limited(
            &v.launcher,
            Kind::PythonLauncher,
            &Fake::default(),
            MAX_WALK_ENTRIES,
            Duration::ZERO,
        );
        assert_eq!(problems(&r)[0].0, Problem::Unfinished);
    }

    #[test]
    fn a_network_volume_cannot_be_told() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        for network in [Some(true), None] {
            let f = Fake {
                network,
                ..Fake::default()
            };
            let r = check_program_with(&v.launcher, Kind::PythonLauncher, &f);
            assert_eq!(problems(&r)[0].0, Problem::CannotTell, "{network:?}");
        }
    }

    #[test]
    fn the_interpreter_line_is_read_not_run() {
        use super::super::python::{Interp, interpreter};
        let d = tree();
        let f = Fake {
            path: vec![d.path().join("sys")],
            ..Fake::default()
        };
        write(&d.path().join("sys").join("python3"), "");
        let script = |name: &str, text: &str| {
            let p = d.path().join(name);
            write(&p, text);
            p
        };
        let path = |i: Interp| match i {
            Interp::Path(p) => Some(p),
            _ => None,
        };
        assert_eq!(
            path(interpreter(&script("a", "#!/usr/bin/python3 -I\n"), &f)),
            Some(PathBuf::from("/usr/bin/python3"))
        );
        assert_eq!(
            path(interpreter(&script("b", "#!/usr/bin/env python3\n"), &f)),
            Some(d.path().join("sys").join("python3"))
        );
        assert!(matches!(
            interpreter(&script("c", "#!/usr/bin/env -S python3 -I\n"), &f),
            Interp::Unknown
        ));
        assert!(matches!(
            interpreter(&script("c2", "#!/usr/bin/env nothere\n"), &f),
            Interp::Unknown
        ));
        assert_eq!(
            path(interpreter(
                &script(
                    "d",
                    "#!/bin/sh\n'''exec' \"/x/venv/bin/python\" \"$0\" \"$@\"\n' '''\n"
                ),
                &f
            )),
            Some(PathBuf::from("/x/venv/bin/python"))
        );
        // uv's relocatable trampoline names no fixed path.
        assert!(matches!(
            interpreter(
                &script(
                    "e",
                    "#!/bin/sh\n'''exec' \"$(dirname -- \"$(realpath -- \"$0\")\")\"/'python' \"$0\" \"$@\"\n"
                ),
                &f
            ),
            Interp::Unknown
        ));
        assert!(matches!(
            interpreter(&script("f", "\x7fELF...."), &f),
            Interp::None
        ));
        assert!(matches!(
            interpreter(&script("g", "#!python\n"), &f),
            Interp::Unknown
        ));
    }

    #[test]
    fn a_launcher_outside_a_venv_with_an_unreadable_interpreter_cannot_be_told() {
        let d = tree();
        let p = d.path().join("hermes");
        write(&p, "#!/usr/bin/env -S python3 -I\n");
        let r = check(&p);
        assert_eq!(problems(&r)[0], (Problem::CannotTell, Role::Interpreter));
    }

    #[test]
    fn links_are_traced_with_their_folders() {
        let d = tree();
        let real = d.path().join("real");
        write(&real.join("hermes"), "");
        let l1 = d.path().join("l1");
        std::fs::create_dir_all(&l1).unwrap();
        std::os::unix::fs::symlink("../real/hermes", l1.join("hermes")).unwrap();
        let l2 = d.path().join("l2");
        std::fs::create_dir_all(&l2).unwrap();
        std::os::unix::fs::symlink(l1.join("hermes"), l2.join("hermes")).unwrap();
        let t = resolve_traced(&l2.join("hermes")).unwrap();
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(t.real, canon(&real.join("hermes")));
        let dirs: Vec<PathBuf> = t.link_dirs.iter().map(|p| canon(p)).collect();
        assert!(
            dirs.contains(&canon(&l1)) && dirs.contains(&canon(&l2)),
            "{dirs:?}"
        );
    }

    #[test]
    fn an_install_folder_named_after_the_run_is_checked_unless_inside() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let mut r = check(&v.launcher);
        assert!(r.allows_new());
        // Inside the environment: nothing more to check.
        check_named_install_dir_with(&mut r, &v.site, &Fake::default(), MAX_WALK_TIME);
        assert!(r.allows_new());
        // Elsewhere: checked and walked now.
        let other = d.path().join("other");
        write(&other.join("m.py"), "");
        mode(&other.join("m.py"), 0o666);
        check_named_install_dir_with(&mut r, &other, &Fake::default(), MAX_WALK_TIME);
        assert_eq!(problems(&r)[0], (Problem::Anyone, Role::InstallFolder));
    }

    /// What another administrator owns is as good as root's (macOS admin);
    /// any other account's is not.
    #[test]
    fn an_administrator_s_entry_passes_another_account_s_does_not() {
        let admin = Fake {
            admin: true,
            ..Fake::default()
        };
        assert_eq!(judge_as(502, 80, 0o755, true, ME, true, &admin), None);
        assert_eq!(
            judge_as(502, 80, 0o755, true, ME, true, &Fake::default()),
            Some(Problem::OtherAccount)
        );
    }

    /// An access list's finding is the entry's finding.
    #[test]
    fn an_access_list_that_lets_others_write_is_found() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let f = Fake {
            acl: Some(Problem::Group),
            ..Fake::default()
        };
        let r = check_program_with(&v.launcher, Kind::PythonLauncher, &f);
        assert_eq!(problems(&r)[0].0, Problem::Group);
    }

    /// B1: a launcher with no environment (a wrapper script, a copied
    /// launcher): what it loads can't be found by reading.
    #[test]
    fn a_launcher_with_no_environment_cannot_be_told() {
        let d = tree();
        let real = venv(d.path(), &d.path().join("python"));
        let wrapper = d.path().join("bin").join("hermes");
        write(
            &wrapper,
            &format!("#!/bin/sh\nexec {} \"$@\"\n", real.launcher.display()),
        );
        let r = check(&wrapper);
        assert_eq!(problems(&r)[0], (Problem::CannotTell, Role::Interpreter));
        assert!(!r.allows_new() && r.allows_running() != GREY_REFUSED);
    }

    /// S1: a launcher whose `#!` names another environment's python: that
    /// environment is checked and walked too.
    #[test]
    fn the_interpreter_s_own_environment_is_walked_too() {
        let d = tree();
        let a = venv(&d.path().join("a"), &d.path().join("python"));
        let b = venv(&d.path().join("b"), &d.path().join("python"));
        write(
            &a.launcher,
            &format!("#!{}\n", b.root.join("bin").join("python").display()),
        );
        assert!(check(&a.launcher).allows_new());
        let planted = b.site.join("hermes_agent").join("__init__.py");
        mode(&planted, 0o666);
        assert_eq!(problems(&check(&a.launcher))[0].0, Problem::Anyone);
    }

    /// S9: the base Python's own packages, and its library folders.
    #[test]
    fn the_base_python_is_checked() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        std::fs::create_dir_all(d.path().join("python").join("lib").join("python3.12")).unwrap();
        assert!(check(&v.launcher).allows_new());
        mode(
            &d.path().join("python").join("lib").join("python3.12"),
            0o777,
        );
        assert_eq!(
            problems(&check(&v.launcher))[0],
            (Problem::Anyone, Role::BaseInterpreter)
        );
        mode(
            &d.path().join("python").join("lib").join("python3.12"),
            0o755,
        );
        let cfg = v.root.join("pyvenv.cfg");
        let text = std::fs::read_to_string(&cfg).unwrap();
        write(
            &cfg,
            &format!("{text}include-system-site-packages = true\n"),
        );
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::CannotTell);
    }

    /// S2: `.pth` lines as Python reads them.
    #[test]
    fn pth_files_are_read_as_python_reads_them() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let open = d.path().join("open");
        std::fs::create_dir_all(&open).unwrap();
        mode(&open, 0o777);
        // A path with trailing whitespace, missing now: whoever can create
        // it later could plant code, so where it would be is checked.
        write(
            &v.site.join("a.pth"),
            &format!("\u{feff}# comment\n{}\t \n", open.join("later").display()),
        );
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        std::fs::remove_file(v.site.join("a.pth")).unwrap();
        // A zip or egg file on the path.
        let egg = d.path().join("lib.egg");
        write(&egg, "");
        mode(&egg, 0o666);
        write(&v.site.join("b.pth"), &format!("{}\n", egg.display()));
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        std::fs::remove_file(v.site.join("b.pth")).unwrap();
        // A file that is not text can't be read: cannot tell.
        std::fs::write(v.site.join("c.pth"), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::CannotTell);
    }

    /// A run that fails after an earlier one showed a refusal: the
    /// refusal stays, and the failure adds "can't tell" (for `find`'s runs
    /// and for `ls`'s).
    #[test]
    fn a_failed_run_never_drops_what_an_earlier_one_found() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let deep = v.site.join("hermes_agent").join("__init__.py");
        let anyone = format!(
            "-rw-r--r--@ 1 alex staff 0 Dec 11 01:59 {}\n 0: group:everyone allow write\n",
            deep.display()
        );
        let other = v.site.join("other.py");
        for (listed_all, texts_all) in [(true, false), (false, true), (false, false)] {
            let host = Fake {
                acls: Some((
                    vec![deep.clone(), other.clone()],
                    listed_all,
                    vec![(deep.clone(), anyone.clone())],
                    texts_all,
                )),
                ..Fake::default()
            };
            let r = check_program_with(&v.launcher, Kind::PythonLauncher, &host);
            let found = problems(&r);
            assert_eq!(
                found[0].0,
                Problem::Anyone,
                "{listed_all} {texts_all}: {found:?}"
            );
            assert!(
                found.iter().any(|(x, _)| *x == Problem::CannotTell),
                "{listed_all} {texts_all}: {found:?}"
            );
            assert!(!r.allows_running() && !r.allows_new());
        }
    }

    /// Real macOS access lists, made with `chmod +a` and read with the
    /// system's own tools: allow, deny, inherited, everyone, on a file deep
    /// inside and on a folder above.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_access_lists_are_read() {
        let acl = |p: &Path, entry: &str| {
            let ok = std::process::Command::new("/bin/chmod")
                .env_clear()
                .args(["+a", entry])
                .arg(p)
                .status()
                .unwrap()
                .success();
            assert!(ok, "chmod +a {entry}");
        };
        let clear = |p: &Path| {
            let _ = std::process::Command::new("/bin/chmod")
                .env_clear()
                .arg("-N")
                .arg(p)
                .status();
        };
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let deep = v.site.join("hermes_agent").join("__init__.py");
        assert!(check(&v.launcher).allows_new());
        // Deny only (as every home folder): passes.
        acl(&deep, "user:nobody deny delete,write");
        acl(&d.path().join("venv"), "group:everyone deny delete");
        assert!(
            check(&v.launcher).allows_new(),
            "{:?}",
            check(&v.launcher).findings
        );
        clear(&deep);
        // Another account may write a file deep inside.
        acl(&deep, "user:nobody allow write");
        assert_eq!(
            problems(&check(&v.launcher))[0],
            (Problem::Group, Role::Environment)
        );
        clear(&deep);
        // Everyone may write it.
        acl(&deep, "group:everyone allow write,append");
        assert_eq!(problems(&check(&v.launcher))[0].0, Problem::Anyone);
        clear(&deep);
        // Inherited: a folder that passes add-file to what is made in it.
        let pkg = v.site.join("hermes_agent");
        acl(
            &pkg,
            "user:nobody allow add_file,file_inherit,directory_inherit",
        );
        write(&pkg.join("later.py"), "");
        let r = check(&v.launcher);
        assert_eq!(problems(&r)[0].0, Problem::Group);
        assert!(
            r.findings.iter().any(|f| f.path.ends_with("later.py")),
            "{:?}",
            r.findings
        );
        clear(&pkg);
        clear(&pkg.join("later.py"));
        assert!(check(&v.launcher).allows_new());
        // A folder above the environment.
        acl(d.path(), "user:nobody allow add_subdirectory,delete_child");
        let r = check(&v.launcher);
        assert_eq!(problems(&r)[0].0, Problem::Group, "{:?}", r.findings);
        clear(d.path());
        clear(&d.path().join("venv"));
        assert!(check(&v.launcher).allows_new());
        // A list hidden from reading ("deny readsecurity", which a
        // recursive find passes over in silence): cannot tell, never a pass.
        acl(&deep, "user:nobody allow write");
        acl(&deep, "group:everyone deny readsecurity");
        let r = check(&v.launcher);
        assert!(!r.allows_new(), "{:?}", r.findings);
        assert!(
            r.findings.iter().any(|f| f.problem == Problem::CannotTell),
            "{:?}",
            r.findings
        );
        clear(&deep);
        assert!(check(&v.launcher).allows_new());
        // A link on the way to the program, with a list of its own.
        let bin = d.path().join("local-bin");
        std::fs::create_dir_all(&bin).unwrap();
        let link = bin.join("hermes");
        std::os::unix::fs::symlink(&v.launcher, &link).unwrap();
        assert!(check(&link).allows_new());
        let ok = std::process::Command::new("/bin/chmod")
            .env_clear()
            .args(["-h", "+a", "user:nobody allow delete"])
            .arg(&link)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        assert_eq!(problems(&check(&link))[0], (Problem::Group, Role::Link));
    }

    /// One batch, one file whose list may not be read and one that
    /// everyone may write, in both orders: `find` and `ls` each fail for
    /// the first, and what they did say about the second still refuses.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_run_keeps_what_it_said_about_the_others() {
        let chmod = |p: &Path, entry: &str| {
            let ok = std::process::Command::new("/bin/chmod")
                .env_clear()
                .args(["+a", entry])
                .arg(p)
                .status()
                .unwrap()
                .success();
            assert!(ok, "chmod +a {entry}");
        };
        for (hidden, open) in [("a.py", "b.py"), ("b.py", "a.py")] {
            let d = tree();
            let v = venv(d.path(), &d.path().join("python"));
            let hidden = v.site.join(hidden);
            let open = v.site.join(open);
            write(&hidden, "");
            write(&open, "");
            chmod(&hidden, "user:nobody allow write");
            chmod(&hidden, "group:everyone deny readsecurity");
            chmod(&open, "group:everyone allow write");
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let both = [hidden.clone(), open.clone()];
            let (listed, all) = super::super::macos_acl::listed(&both, deadline);
            assert!(!all, "find said all");
            let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
            assert!(
                listed.iter().any(|p| canon(p) == canon(&open)),
                "{listed:?}"
            );
            let (texts, all) = super::super::macos_acl::texts(&both, deadline);
            assert!(!all, "ls said all");
            let none = |_: &str, _: &str| false;
            let text = &texts
                .iter()
                .find(|(p, _)| *p == open)
                .unwrap_or_else(|| panic!("{texts:?}"))
                .1;
            assert_eq!(
                super::super::macos_acl::judge(text, &none),
                Some(Problem::Anyone)
            );
            // The whole check: refused, with "can't tell" beside it.
            let r = check(&v.launcher);
            let found = problems(&r);
            assert_eq!(found[0].0, Problem::Anyone, "{found:?}");
            assert!(
                found.iter().any(|(p, _)| *p == Problem::CannotTell),
                "{found:?}"
            );
            assert!(!r.allows_running() && !r.allows_new());
        }
    }

    /// An environment whose `site-packages` passes an access list that
    /// only denies down to `n` files with long names (a folder shared or
    /// managed so), so the paths need several batches.
    #[cfg(target_os = "macos")]
    fn inherited_deny_lists(n: usize) -> (tempfile::TempDir, Venv) {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let ok = std::process::Command::new("/bin/chmod")
            .env_clear()
            .args([
                "+a",
                "group:everyone deny delete,file_inherit,directory_inherit",
            ])
            .arg(&v.site)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let long = "m".repeat(200);
        for i in 0..n {
            write(&v.site.join(format!("{long}{i}.py")), "");
        }
        (d, v)
    }

    /// Many entries with an inherited list that only denies: read in
    /// batches and not refused. (No clock here: the time is proved by the
    /// test below, with a margin a busy computer does not eat.)
    #[cfg(target_os = "macos")]
    #[test]
    fn many_inherited_deny_lists_pass() {
        let (_d, v) = inherited_deny_lists(800);
        let r = check(&v.launcher);
        assert!(r.allows_new(), "{:?}", r.findings);
    }

    /// 10,000 entries with inherited lists finish within a running setup's
    /// time ([`MAX_WALK_TIME_RUNNING`]). Matching `ls`'s answer to the
    /// paths grew with the square of the entries: this was unfinished
    /// after 30 s (#1342); matched by name it takes about a second.
    #[cfg(target_os = "macos")]
    #[test]
    fn ten_thousand_inherited_lists_finish_in_a_running_setups_time() {
        let (_d, v) = inherited_deny_lists(10_000);
        let r = check_program_limited(
            &v.launcher,
            Kind::PythonLauncher,
            &Fake::default(),
            MAX_WALK_ENTRIES,
            MAX_WALK_TIME_RUNNING,
        );
        assert!(r.findings.is_empty(), "{:?}", r.findings);
    }

    /// A uv environment's `bin/python` is an absolute link to an
    /// interpreter that is checked too. With an access list on the link
    /// and on its target (a managed Mac), each `ls` line is still its own
    /// entry's: no "can't tell" (#1342; it was, when a link's target was
    /// taken for an entry).
    #[cfg(target_os = "macos")]
    #[test]
    fn an_absolute_link_and_its_checked_target_both_with_lists_pass() {
        let d = tree();
        let v = venv(d.path(), &d.path().join("python"));
        let link = v.root.join("bin").join("python");
        let target = std::fs::read_link(&link).unwrap();
        assert!(target.is_absolute(), "{}", target.display());
        for (flags, p) in [("-h", &link), ("", &target)] {
            let mut c = std::process::Command::new("/bin/chmod");
            c.env_clear();
            if !flags.is_empty() {
                c.arg(flags);
            }
            let ok = c
                .args(["+a", "group:everyone deny delete"])
                .arg(p)
                .status()
                .unwrap()
                .success();
            assert!(ok, "chmod {flags} {}", p.display());
        }
        let r = check(&v.launcher);
        assert!(r.allows_new(), "{:?}", r.findings);
    }

    /// Measures the walk on a real Hermes environment (#1342): not run by
    /// default. `BATONLY_MEASURE_HERMES=<launcher> cargo test ... -- --ignored
    /// measure_the_walk --nocapture`.
    #[test]
    #[ignore = "measures a real install when asked"]
    fn measure_the_walk() {
        let Some(bin) = std::env::var_os("BATONLY_MEASURE_HERMES") else {
            return;
        };
        let started = std::time::Instant::now();
        let r = check_program(
            Path::new(&bin),
            Kind::PythonLauncher,
            &std::env::temp_dir(),
            MAX_WALK_TIME_RUNNING,
        );
        eprintln!(
            "trust check: {:?}, roots {}, findings {:?}",
            started.elapsed(),
            r.checked_roots.len(),
            r.findings
                .iter()
                .map(|f| (f.problem, f.role))
                .collect::<Vec<_>>()
        );
    }
}

// ------------------------------------------- Windows: real lists (#1342)
// `C:\`'s line is what `icacls /save` wrote on a real PC; the others are
// built from what icacls showed there in words, or (`C:\hermes-pinned`)
// from what Windows passes down from `C:\`. The rules are pure: these run
// on every system.

/// The `D:` line `icacls C:\ /save` wrote on a Windows 11 PC, whole (232
/// characters): the D part, then an S part with `C:\`'s integrity label.
const C_ROOT_SAVED: &str = "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)(A;OICIIO;SDGXGWGR;;;AU)(A;;LC;;;AU)(A;;0x1000a1;;;S-1-15-3-65536-1888954469-739942743-1668119174-2468466756-4239452838-1296943325-355587736-700089176)S:P(ML;OINPIO;NW;;;HI)";
/// The app-container capability SID in those lists.
const APP_SID: &str = "S-1-15-3-65536-1888954469-739942743-1668119174-2468466756-4239452838-1296943325-355587736-700089176";

/// `C:\Users` on that PC, from icacls's words: SYSTEM `(OI)(CI)(F)`,
/// Administrators `(OI)(CI)(F)`, Users `(RX)` and `(OI)(CI)(IO)(GR,GE)`,
/// Everyone `(RX)` and `(OI)(CI)(IO)(GR,GE)`, the app container `(S,RD,X)`.
fn c_users_saved() -> String {
    format!(
        "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;BU)(A;OICIIO;GXGR;;;BU)(A;;0x1200a9;;;WD)(A;OICIIO;GXGR;;;WD)(A;;0x100021;;;{APP_SID})"
    )
}

/// The person's folder: SYSTEM, Administrators and the person
/// `(OI)(CI)(F)`, the app container `(S,X)`.
fn person_saved() -> String {
    format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{ME})(A;;0x100020;;;{APP_SID})")
}

/// `hermes-pinned` made in the person's folder: what it inherits.
fn person_pinned_saved() -> String {
    format!("D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;{ME})")
}

/// `C:\hermes-pinned`: what a folder made in `C:\` inherits from
/// [`C_ROOT_SAVED`] (Authenticated Users' inherit-only Modify becomes its
/// own, mapped and as the generic rights it passes on).
const C_ROOT_PINNED_SAVED: &str = "D:AI(A;OICIID;FA;;;BA)(A;OICIID;FA;;;SY)(A;OICIID;0x1200a9;;;BU)(A;ID;0x1301bf;;;AU)(A;OICIIOID;SDGXGWGR;;;AU)";

/// A service account's own entry, as `icacls /save` writes it: NETWORK
/// SERVICE as `NS`, LOCAL SERVICE as `LS` (CI's Windows runner runs as
/// NETWORK SERVICE: `D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FA;;;NS)`
/// is its own closed folder). The alias is that account's only: for any
/// other account it is someone else.
#[test]
fn windows_a_service_accounts_own_entry_is_its_own() {
    let ns = "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FA;;;NS)";
    let ls = "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;FA;;;LS)";
    assert_eq!(win::leaf(ns, "S-1-5-20", true), None);
    assert_eq!(win::leaf(ls, "S-1-5-19", true), None);
    assert_eq!(win::leaf(ns, ME, true), Some(Problem::Group));
    assert_eq!(win::leaf(ls, "S-1-5-20", true), Some(Problem::Group));
    assert_eq!(win::leaf(ns, "S-1-5-19", true), Some(Problem::Group));
}

#[test]
fn windows_the_saved_c_root_line_is_read_whole() {
    assert_eq!(C_ROOT_SAVED.len(), 232);
    // Before #1342's fix the S part's entry was read as text that is not
    // an entry, and `C:\` (so every program) was "cannot tell".
    let d_part = C_ROOT_SAVED.split_once("S:").unwrap().0;
    assert_eq!(
        crate::neutral_path::without_sacl(&C_ROOT_SAVED[2..]),
        &d_part[2..]
    );
    // Creating entries (`LC`) and the inherit-only Modify of
    // Authenticated Users do not count for `C:\` itself.
    assert_eq!(
        win::others_hold(C_ROOT_SAVED, ME, win::REPLACE_CHILD, Applies::OnSelf),
        None
    );
    assert_eq!(win::replaceable(C_ROOT_SAVED, &c_users_saved(), ME), None);
    // The full rule still sees the Modify it passes on.
    assert_eq!(
        win::others_hold(C_ROOT_SAVED, ME, win::WRITE, Applies::SelfAndChildren),
        Some(Problem::Anyone)
    );
}

#[test]
fn windows_a_full_chain_from_the_lists_of_a_real_pc() {
    // C:\ -> C:\Users -> the person's folder -> hermes-pinned in it.
    let (users, person, pinned) = (c_users_saved(), person_saved(), person_pinned_saved());
    assert_eq!(win::replaceable(C_ROOT_SAVED, &users, ME), None);
    assert_eq!(win::replaceable(&users, &person, ME), None);
    assert_eq!(win::replaceable(&person, &pinned, ME), None);
    assert_eq!(win::leaf(&pinned, ME, true), None);
    assert_eq!(win::leaf(&pinned, ME, false), None);
    // C:\hermes-pinned: anyone who can sign in may delete or change it.
    assert_eq!(
        win::replaceable(C_ROOT_SAVED, C_ROOT_PINNED_SAVED, ME),
        Some(Problem::Anyone)
    );
    assert_eq!(
        win::leaf(C_ROOT_PINNED_SAVED, ME, true),
        Some(Problem::Anyone)
    );
}

#[test]
fn windows_app_container_entries_that_only_read_count_for_no_one() {
    // `(S,RD,RA,X)`, `(S,RD,X)`, `(S,X)`: read and pass through only.
    for rights in ["0x1000a1", "0x100021", "0x100020"] {
        let sddl = format!("D:PAI(A;OICI;FA;;;SY)(A;;{rights};;;{APP_SID})");
        assert_eq!(win::leaf(&sddl, ME, true), None, "{rights}");
        assert_eq!(win::replaceable(&sddl, &sddl, ME), None, "{rights}");
    }
    // One that may write is another account's, never passed over.
    let writes = format!("D:PAI(A;OICI;FA;;;SY)(A;;0x100116;;;{APP_SID})");
    assert_eq!(win::leaf(&writes, ME, true), Some(Problem::Group));
}

/// A capability SID as Windows gives an app container's capability
/// (`S-1-15-3-1024-...`), not the one in `C:\`'s list.
const CAP_SID: &str = "S-1-15-3-1024-1065365936-1281604716-3511738428-1654721687-432734479-3232135806-4053264122-3456934681";

/// #1383: the default list of a person's own folder, `hermes-pinned`, its
/// `bin` and `hermes.exe`, as Windows sets it: SYSTEM, Administrators and
/// the person with full control, and on the person's folder one capability
/// SID with SYNCHRONIZE and EXECUTE only. Built with the entries' own flags:
/// the person's folder holds them explicitly, each folder and file below
/// holds what it inherits (`ID`).
fn hermes_chain_lists(me: &str) -> [String; 4] {
    [
        format!("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{me})(A;;0x100020;;;{CAP_SID})"),
        format!("D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;{me})"),
        format!("D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;{me})"),
        format!("D:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;FA;;;{me})"),
    ]
}

#[test]
fn windows_the_default_lists_of_a_hermes_in_the_persons_own_folder_pass() {
    let [user, pinned, bin, exe] = hermes_chain_lists(ME);
    // The file, its folder, then each folder above and the entry below it.
    assert_eq!(win::leaf(&exe, ME, false), None);
    assert_eq!(win::leaf(&bin, ME, true), None);
    assert_eq!(win::leaf(&pinned, ME, true), None);
    assert_eq!(win::leaf(&user, ME, true), None);
    assert_eq!(win::replaceable(&bin, &exe, ME), None);
    assert_eq!(win::replaceable(&pinned, &bin, ME), None);
    assert_eq!(win::replaceable(&user, &pinned, ME), None);
    assert_eq!(win::replaceable(&c_users_saved(), &user, ME), None);
}

#[test]
fn windows_a_second_administrator_does_not_make_an_administrators_own_folder_unsafe() {
    // #1383: an administrator's own folder, seen by Batonly running as that
    // administrator. The other administrator reaches it only through
    // BUILTIN\Administrators, which is trusted, as is SYSTEM.
    let [user, pinned, bin, exe] = hermes_chain_lists(ME);
    for l in [&user, &pinned, &bin, &exe] {
        assert_eq!(win::leaf(l, ME, true), None, "{l}");
    }
    // The same lists seen from the other administrator's own account: the
    // first one is another account, and is named so.
    let other_admin = "S-1-5-21-1-2-3-1002";
    assert_eq!(win::leaf(&user, other_admin, true), Some(Problem::Group));
    // A real third account on the list stays a finding, and the owner of a
    // third account is not a trusted owner.
    let third = format!("{user}(A;OICI;0x1301bf;;;S-1-5-21-1-2-3-1003)");
    assert_eq!(win::leaf(&third, ME, true), Some(Problem::Group));
    assert!(win::owner_ok(ME, ME) && win::owner_ok("S-1-5-32-544", ME));
    assert!(!win::owner_ok("S-1-5-21-1-2-3-1003", ME));
}

/// #1383, suspect (a): the owner. Files made by an elevated administrator
/// are owned by Administrators; SYSTEM and `TrustedInstaller` own system
/// folders. All three are trusted, as is the account itself, whatever the
/// case of the SID text; a third account is not, and neither is a SID of
/// another kind. (The owner is read as bytes, never looked up by name, so a
/// SID Windows cannot name is judged the same way.)
#[test]
fn windows_the_owner_is_judged_by_its_sid_alone() {
    for owner in [
        ME,
        "S-1-5-18",
        "S-1-5-32-544",
        win::TRUSTED_INSTALLER,
        &win::TRUSTED_INSTALLER.to_ascii_lowercase(),
        &ME.to_ascii_lowercase(),
    ] {
        assert!(win::owner_ok(owner, ME), "{owner}");
    }
    for owner in [
        "S-1-5-21-1-2-3-1002", // another account
        "S-1-5-32-545",        // Users
        "S-1-1-0",             // Everyone
        "S-1-3-0",             // Creator owner
        "S-1-15-3-1024-1-2-3-4-5-6-7-8",
        "",
    ] {
        assert!(!win::owner_ok(owner, ME), "{owner:?}");
    }
}

/// #1383, suspect (b): the walk up past the user folder. `C:\`'s own
/// entries (Authenticated Users: append/create-folder `(AD)`, a CREATOR
/// OWNER `(OI)(CI)(IO)(F)`, Users `(RX)`), `C:\Users` (Everyone and Users
/// `(RX)`, owner SYSTEM) and the person's folder, as the walk judges them.
/// Inherit-only entries do not apply to the folder itself, CREATOR OWNER is
/// trusted, and creating a folder in `C:\` is not replacing an entry in it.
#[test]
fn windows_the_walk_up_past_the_user_folder_finds_nothing_in_the_defaults() {
    let c_root = "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICIIO;FA;;;CO)(A;OICI;0x1200a9;;;BU)(A;OICIIO;0x1301bf;;;AU)(A;;0x4;;;AU)";
    let users = format!(
        "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;BU)(A;OICIIO;GXGR;;;BU)(A;;0x1200a9;;;WD)(A;OICIIO;GXGR;;;WD)(A;;0x100021;;;{APP_SID})"
    );
    let [user, pinned, bin, exe] = hermes_chain_lists(ME);
    assert_eq!(
        win::others_hold(c_root, ME, win::REPLACE_CHILD, Applies::OnSelf),
        None
    );
    assert_eq!(win::replaceable(c_root, &users, ME), None);
    assert_eq!(win::replaceable(&users, &user, ME), None);
    assert_eq!(win::replaceable(&user, &pinned, ME), None);
    assert_eq!(win::replaceable(&pinned, &bin, ME), None);
    assert_eq!(win::replaceable(&bin, &exe, ME), None);
    // None of the lists is read as "can't tell" either.
    for l in [c_root, users.as_str(), &user, &pinned, &bin, &exe] {
        assert_ne!(
            win::others_hold(
                l,
                ME,
                win::REPLACE_CHILD | win::WRITE,
                Applies::SelfAndChildren
            ),
            Some(Problem::CannotTell),
            "{l}"
        );
    }
    // What does refuse: Authenticated Users able to delete in `C:\` itself
    // (its own entry, not inherit-only; Modify alone has no delete-child).
    let open = "D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;;0x1f01ff;;;AU)";
    assert_eq!(
        win::others_hold(open, ME, win::REPLACE_CHILD, Applies::OnSelf),
        Some(Problem::Anyone)
    );
}

/// #1383, suspect (c): a SID Windows cannot name (the capability SID) is
/// never looked up: it is text in the list. Only a list or entry that cannot
/// be read gives "can't tell".
#[test]
fn windows_a_sid_without_a_name_is_not_cannot_tell() {
    let [user, ..] = hermes_chain_lists(ME);
    assert_eq!(win::leaf(&user, ME, true), None);
    // An entry in a shape not read (a conditional entry) is "can't tell",
    // for any SID: the one way left for such an entry to give up.
    let odd = format!("{user}(XA;;0x100020;;;{CAP_SID};(Member_of {{SY}}))");
    assert_eq!(win::leaf(&odd, ME, true), Some(Problem::CannotTell));
}

#[test]
fn windows_only_a_well_formed_s_part_is_cut_off() {
    const D: &str = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
    let read = |sddl: &str| win::leaf(sddl, ME, true);
    // Whole S parts: nothing in them is a right.
    for s in [
        "S:P(ML;OINPIO;NW;;;HI)",
        "S:(AU;SA;FA;;;WD)",
        "S:AI(AU;SAID;FA;;;WD)(ML;;NW;;;HI)",
        "S:PAI(ML;OINPIO;NW;;;HI)(OU;SA;CC;;;WD)",
    ] {
        assert_eq!(read(&format!("{D}{s}")), None, "{s}");
    }
    // Anything else after the D part is not read as an S part.
    for s in [
        "S",
        "S:",
        "S:P",
        "S:P(",
        "S:P(ML;OINPIO;NW;;;HI",
        "S:P(ML;OINPIO;NW;;;HI)x",
        "S:P(ML;OINPIO;NW;;HI)",
        "S:P(ML;OINPIO;NW;;;HI;x)",
        "S:P(A;;FA;;;SY)",
        "S:P(ML;OINPIO;NW;;;HI)(A;;FA;;;SY)",
        "S:P(ML;OINPIO;NW;;;HI)S:(AU;SA;FA;;;WD)",
        "S:X(ML;OINPIO;NW;;;HI)",
        "S:P(XU;SA;FA;;;WD;(x))",
        "S:(AU;;;;;)",
        "S:(ML;;NW;;;)",
        "S:PP(ML;OINPIO;NW;;;HI)",
        "S:PAIAI(ML;OINPIO;NW;;;HI)",
        "S:P(ML;OINPIO;NW;;;HI) ",
        "x S:P(ML;OINPIO;NW;;;HI)",
    ] {
        assert_eq!(read(&format!("{D}{s}")), Some(Problem::CannotTell), "{s}");
    }
    // Nothing in the D part is hidden by an S part, before it or after.
    assert_eq!(
        read("D:PAI(A;;FA;;;SY)(A;;FA;;;WD)S:P(ML;OINPIO;NW;;;HI)"),
        Some(Problem::Anyone)
    );
    assert_eq!(
        read("D:PAI(A;;FA;;;SY)S:P(ML;OINPIO;NW;;;HI)(A;;FA;;;WD)"),
        Some(Problem::Anyone)
    );
    assert_eq!(
        read(&format!(
            "D:PAI(A;;FA;;;SY)S:P(ML;OINPIO;NW;;;HI)(A;;FA;;;{OTHER})"
        )),
        Some(Problem::Group)
    );
    // An S part with no D entries before it is no D part.
    assert_eq!(read("D:PS:P(ML;OINPIO;NW;;;HI)"), Some(Problem::CannotTell));
}

#[test]
fn windows_the_saved_c_root_line_cut_anywhere_in_its_s_part_is_refused() {
    let rule = |s: &str| win::others_hold(s, ME, win::REPLACE_CHILD, Applies::OnSelf);
    let d_end = C_ROOT_SAVED.find("S:").unwrap();
    assert_eq!(rule(C_ROOT_SAVED), None);
    // The D part alone is a whole list (the file reader, not this one,
    // tells a cut file from a whole one).
    assert_eq!(rule(&C_ROOT_SAVED[..d_end]), None);
    for n in d_end + 1..C_ROOT_SAVED.len() {
        assert_eq!(
            rule(&C_ROOT_SAVED[..n]),
            Some(Problem::CannotTell),
            "cut after {n}: {}",
            &C_ROOT_SAVED[..n]
        );
    }
    // A cut inside the D part, except right after a whole entry, is never
    // "no one" (a cut entry is read as far as it goes: an account cut to
    // "B" is someone else's).
    for n in 0..d_end {
        let cut = &C_ROOT_SAVED[..n];
        if !cut.ends_with(')') {
            assert_ne!(rule(cut), None, "cut after {n}: {cut}");
        }
    }
}

/// The real lists of this Windows machine's own folders, read as the
/// connector reads them: `C:\` and `C:\Users` are read (owner and list)
/// and pass the rule for folders above; a folder this test makes and
/// closes to this account passes the full rule; opened to Authenticated
/// Users (Modify) it is anyone's. A list or owner that can't be read is
/// said, with its path and why: never passed over.
#[cfg(windows)]
#[test]
fn windows_real_folders_are_read_and_judged() {
    let scratch = tempfile::tempdir().unwrap();
    let host = System {
        scratch: scratch.path(),
    };
    let me = host.my_sid().expect("this account's SID");
    let read = |p: &Path| -> String {
        match (host.owner_sid(p), host.dacl(p)) {
            (Ok(owner), Ok(sddl)) => {
                assert!(
                    win::owner_ok(&owner, &me),
                    "{}: owned by {owner}, not a trusted owner",
                    p.display()
                );
                sddl
            }
            (owner, sddl) => panic!(
                "{}: cannot read it (owner: {owner:?}; list: {sddl:?})",
                p.display()
            ),
        }
    };
    let root = read(Path::new(r"C:\"));
    let users = read(Path::new(r"C:\Users"));
    assert_eq!(
        win::others_hold(&root, &me, win::REPLACE_CHILD, Applies::OnSelf),
        None,
        "C:\\: {root}"
    );
    assert_eq!(
        win::replaceable(&root, &users, &me),
        None,
        "C:\\: {root}\nC:\\Users: {users}"
    );
    // #1383: and as the folder above a person's own folder (on a Windows
    // 11 24H2 its text ends with a null SACL, [`TESS2_SAVED`]).
    assert_eq!(
        win::others_hold(&users, &me, win::REPLACE_CHILD, Applies::OnSelf),
        None,
        "C:\\Users: {users}"
    );

    let icacls = |args: &[&str]| {
        let system_root = std::env::var_os("SystemRoot").unwrap();
        let out =
            std::process::Command::new(PathBuf::from(&system_root).join(r"System32\icacls.exe"))
                .env_clear()
                .env("SystemRoot", &system_root)
                .args(args)
                .output()
                .unwrap();
        assert!(out.status.success(), "icacls {args:?}: {out:?}");
    };
    let folder = tempfile::tempdir().unwrap();
    let f = folder.path().to_str().unwrap();
    icacls(&[
        f,
        "/inheritance:r",
        "/grant:r",
        &format!("*{me}:(OI)(CI)F"),
        "*S-1-5-18:(OI)(CI)F",
        "*S-1-5-32-544:(OI)(CI)F",
    ]);
    let closed = read(folder.path());
    assert_eq!(win::leaf(&closed, &me, true), None, "{f}: {closed}");
    icacls(&[f, "/grant", "*S-1-5-11:(OI)(CI)M"]);
    let open = read(folder.path());
    assert_eq!(
        win::leaf(&open, &me, true),
        Some(Problem::Anyone),
        "{f}: {open}"
    );
}

/// `ls`'s line is matched to the paths of its batch by name, by what the
/// line says it is: a link's entry is the name before ` -> ` (its target
/// is never taken for it, also when the target is checked too, as a uv
/// environment's absolute `bin/python`); any other entry's name ends the
/// line. A name that holds ` -> ` is never taken for another path: when it
/// is not clear whose the line is, it belongs to more than one and is not
/// used ("can't tell").
#[test]
fn an_ls_line_belongs_to_the_entry_it_names() {
    let owners = |batch: &[&'static str], head: &str| -> Vec<&'static str> {
        let mut by_name: std::collections::HashMap<&str, Vec<usize>> =
            std::collections::HashMap::new();
        for (i, n) in batch.iter().enumerate() {
            by_name.entry(*n).or_default().push(i);
        }
        let mut got: Vec<&'static str> = macos_acl::owners_of(head, &by_name)
            .into_iter()
            .map(|i| batch[i])
            .collect();
        got.sort_unstable();
        got
    };
    let file = |name: &str| format!("-rw-r--r--  1 me  staff  0 Dec 11 03:50 {name}");
    let link =
        |name: &str, to: &str| format!("lrwxr-xr-x  1 me  staff  1 Dec 11 03:50 {name} -> {to}");
    // An absolute link to a path that is checked too, both with a list:
    // each line is its own entry's.
    let venv = ["/v/bin/python", "/uv/bin/python3.12"];
    assert_eq!(
        owners(&venv, &link("/v/bin/python", "/uv/bin/python3.12")),
        ["/v/bin/python"]
    );
    assert_eq!(
        owners(&venv, &file("/uv/bin/python3.12")),
        ["/uv/bin/python3.12"]
    );
    // A file whose name holds " -> ": never taken for the path after it.
    let arrow = ["/d/a -> /d/b", "/d/b", "/d/a"];
    assert_eq!(
        owners(&arrow, &file("/d/a -> /d/b")),
        ["/d/a -> /d/b", "/d/b"]
    );
    assert_eq!(owners(&arrow[..1], &file("/d/a -> /d/b")), ["/d/a -> /d/b"]);
    // A link whose name holds " -> ": its line could be either name's, so
    // it is not clear when both are asked for, and is the one's otherwise.
    let named = ["/e/x -> y", "/e/x"];
    assert_eq!(
        owners(&named, &link("/e/x -> y", "/t")),
        ["/e/x", "/e/x -> y"]
    );
    assert_eq!(owners(&named[..1], &link("/e/x -> y", "/t")), ["/e/x -> y"]);
    // A name that is another's last word, a path asked for twice, a line
    // of no path asked for, an empty line.
    let words = ["/a/b c", "c", "/y/twice", "/y/twice"];
    assert_eq!(owners(&words, &file("/a/b c")), ["/a/b c", "c"]);
    let mut by_name: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (i, n) in words.iter().enumerate() {
        by_name.entry(*n).or_default().push(i);
    }
    assert_eq!(macos_acl::owners_of(&file("/y/twice"), &by_name), [2, 3]);
    assert_eq!(owners(&words, &file("/not/asked")), Vec::<&str>::new());
    assert_eq!(owners(&words, ""), Vec::<&str>::new());
}

// ----------------------------------- Windows: a launcher copied out (#1342)
// install-hermes.sh puts a copy of `venv\Scripts\hermes.exe` at
// `bin\hermes.exe`. Real files, read as on Windows on every system (on the
// Windows leg with Windows's own file calls).

/// `<prefix>\venv` with `pyvenv.cfg` (`cfg`, when given) and
/// `Scripts\hermes.exe` holding `original`, and `bin\hermes.exe` holding
/// `copy`. Returns the prefix and the copy's path.
fn copied_layout(
    cfg: Option<&str>,
    original: Option<&[u8]>,
    copy: &[u8],
) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let venv = d.path().join("venv");
    std::fs::create_dir_all(venv.join("Scripts")).unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    if let Some(c) = cfg {
        std::fs::write(venv.join("pyvenv.cfg"), c).unwrap();
    }
    if let Some(o) = original {
        std::fs::write(venv.join("Scripts").join("hermes.exe"), o).unwrap();
    }
    let launcher = d.path().join("bin").join("hermes.exe");
    std::fs::write(&launcher, copy).unwrap();
    (d, launcher)
}

/// A launcher's bytes: a stand-in trampoline (no `#!`), long enough for
/// several pieces of the comparison.
fn trampoline() -> Vec<u8> {
    (0..200_000u32).map(|i| (i % 251) as u8).collect()
}

#[test]
fn windows_a_copied_launcher_is_read_with_its_environment() {
    let bytes = trampoline();
    let cfg = "home = C:\\Python312\nversion_info = 3.12\n";
    let (d, launcher) = copied_layout(Some(cfg), Some(&bytes), &bytes);
    let f = python::discover_as(&launcher, &Fake::default(), true);
    // The environment beside the launcher's folder, and its own launcher
    // (paths as the check reads them: compared by their last parts).
    assert_eq!(f.venvs.len(), 1, "{:?}", f.venvs);
    assert!(f.venvs[0].ends_with("venv"), "{:?}", f.venvs);
    assert_eq!(
        f.launcher_original.as_deref(),
        Some(f.venvs[0].join("Scripts").join("hermes.exe").as_path())
    );
    assert!(f.cannot_tell.is_empty(), "{:?}", f.cannot_tell);
    // On macOS and Linux nothing changes: a launcher in no environment is
    // "can't tell".
    let f = python::discover_as(&launcher, &Fake::default(), false);
    assert!(f.venvs.is_empty() && f.launcher_original.is_none());
    assert_eq!(f.cannot_tell.len(), 1, "{:?}", f.cannot_tell);
    assert!(f.cannot_tell[0].ends_with(Path::new("bin").join("hermes.exe")));
    drop(d);
}

/// #1383: the layout `install-hermes.sh` makes on Windows: `bin\hermes.exe`
/// a `cp` of `venv\Scripts\hermes.exe` (same bytes), `venv\pyvenv.cfg`
/// with `home` in the prefix's own `.uv-python` (`UV_PYTHON_INSTALL_DIR`,
/// `only-managed`), an editable install pointing into `src`. Nothing is
/// "can't tell", and every folder the check reads is inside the prefix, so
/// the base Python can be no other account's or `C:\PythonXY`.
/// #1383, Tess's evidence (win-acl-chain-and-python.md): the chain of the
/// program and of the Python home, each with its owner as seen on the VM.
/// `C:\` is owned by `TrustedInstaller`, `C:\Users` and each user folder by
/// SYSTEM (not the user), `hermes-pinned`, `bin` and `hermes.exe` by the
/// account; each holds only SYSTEM, Administrators and the account, the
/// user folder also a capability SID with `(S,X)`.
fn tess_chain(me: &str) -> Vec<win::Read> {
    let [user, pinned, bin, exe] = hermes_chain_lists(me);
    let own = |l: String| (Ok(me.to_owned()), Ok(l));
    let system = |l: String| (Ok("S-1-5-18".to_owned()), Ok(l));
    vec![
        own(exe),
        own(bin),
        own(pinned),
        system(user),
        system(c_users_saved()),
        (
            Ok(win::TRUSTED_INSTALLER.to_owned()),
            Ok(C_ROOT_SAVED.to_owned()),
        ),
    ]
}

/// #1383: uv's minor-version link. `home` in `pyvenv.cfg` is
/// `.uv-python\cpython-3.14-windows-x86_64-none`, a directory link (on
/// Windows a junction; a symlink stands in for it here) to the real
/// `cpython-3.14.10-...` folder beside it. The check follows it one
/// component at a time, so the real folder is judged, and so is the folder
/// the link was read in; the link itself is not judged and nothing is
/// "can't tell". A link that leaves the prefix is judged where it lands.
#[cfg(unix)]
#[test]
fn windows_a_uv_minor_version_link_is_followed_and_both_ends_are_judged() {
    let d = tempfile::tempdir().unwrap();
    let prefix = std::fs::canonicalize(d.path()).unwrap();
    let uv = prefix.join(".uv-python");
    let real = uv.join("cpython-3.14.10-windows-x86_64-none");
    let link = uv.join("cpython-3.14-windows-x86_64-none");
    std::fs::create_dir_all(real.join("Lib")).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // Reading `home = <link>` as the check does.
    let t = resolve_traced(&link).unwrap();
    assert_eq!(t.real, real);
    assert_eq!(t.links, vec![link.clone()]);
    assert_eq!(t.link_dirs, vec![uv.clone()]);
    // Relative target, as a link made in its own folder.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("cpython-3.14.10-windows-x86_64-none", &link).unwrap();
    let t = resolve_traced(&link).unwrap();
    assert_eq!(
        (t.real.clone(), t.link_dirs.clone()),
        (real.clone(), vec![uv.clone()])
    );
    // Both ends are inside the prefix: the entries judged are the real
    // folder and the folders above it, and the folder the link sits in
    // (itself one of those). With the owners and lists of Tess's chain
    // there is no finding for either.
    assert!(t.real.starts_with(&prefix) && t.link_dirs.iter().all(|l| l.starts_with(&prefix)));
    let own = |l: &str| (Ok(ME.to_owned()), Ok(l.to_owned()));
    let inherited = "D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;S-1-5-21-1-2-3-1001)";
    let [user, pinned, ..] = hermes_chain_lists(ME);
    let chain: Vec<win::Read> = vec![
        own(inherited),
        own(inherited), // .uv-python
        own(&pinned),
        (Ok("S-1-5-18".to_owned()), Ok(user)),
        (Ok("S-1-5-18".to_owned()), Ok(c_users_saved())),
        (
            Ok(win::TRUSTED_INSTALLER.to_owned()),
            Ok(C_ROOT_SAVED.to_owned()),
        ),
    ];
    assert_eq!(win::judge_chain(&chain, ME, true, false), vec![]);
    assert_eq!(win::judge_chain(&chain[1..], ME, true, false), vec![]);
    // A link that lands in another account's folder is judged there.
    let mut other = chain.clone();
    other[0].0 = Ok("S-1-5-21-1-2-3-1003".to_owned());
    assert_eq!(
        win::judge_chain(&other, ME, true, false),
        vec![(0, Problem::OtherAccount)]
    );
    // And one that lands where anyone can write.
    let mut open = chain;
    open[0].1 = Ok("D:AI(A;OICIID;FA;;;SY)(A;OICIID;0x1301bf;;;AU)".to_owned());
    let found = win::judge_chain(&open, ME, true, false);
    assert!(!found.is_empty() && found.iter().all(|f| *f == (0, Problem::Anyone)));
}

#[test]
fn windows_tess_s_chain_with_its_owners_gives_no_finding() {
    for me in [ME, "S-1-5-21-1-2-3-1002"] {
        let chain = tess_chain(me);
        assert_eq!(win::judge_chain(&chain, me, true, true), vec![], "{me}");
        // The same chain as the Python home's (a folder, the full rule).
        assert_eq!(
            win::judge_chain(&chain[2..], me, true, false),
            vec![],
            "{me}"
        );
    }
}

#[test]
fn windows_the_chain_still_refuses_a_real_third_account_and_a_real_write() {
    let mut chain = tess_chain(ME);
    // A third account owns the program's folder.
    chain[1].0 = Ok("S-1-5-21-1-2-3-1003".to_owned());
    assert_eq!(
        win::judge_chain(&chain, ME, true, true),
        vec![(1, Problem::OtherAccount)]
    );
    // Authenticated Users can write the folder.
    let mut chain = tess_chain(ME);
    chain[1].1 = Ok("D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;0x1301bf;;;AU)".to_owned());
    assert!(win::judge_chain(&chain, ME, true, true).contains(&(1, Problem::Anyone)));
    // A list or an owner that can't be read gives up, and says so.
    let mut chain = tess_chain(ME);
    chain[3].0 = Err("access denied".to_owned());
    chain[2].1 = Err("access denied".to_owned());
    let found = win::judge_chain(&chain, ME, true, true);
    assert!(found.contains(&(3, Problem::CannotTell)));
    assert!(found.contains(&(2, Problem::CannotTell)));
}

#[test]
fn windows_the_layout_install_hermes_makes_is_read_whole_and_inside_the_prefix() {
    let bytes = trampoline();
    let d = tempfile::tempdir().unwrap();
    let prefix = d.path();
    let home = prefix
        .join(".uv-python")
        .join("cpython-3.14-windows-x86_64-none");
    let sp = prefix.join("venv").join("Lib").join("site-packages");
    std::fs::create_dir_all(&sp).unwrap();
    std::fs::create_dir_all(prefix.join("venv").join("Scripts")).unwrap();
    std::fs::create_dir_all(home.join("Lib")).unwrap();
    std::fs::create_dir_all(prefix.join("src")).unwrap();
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::write(
        prefix.join("venv").join("pyvenv.cfg"),
        format!(
            "home = {}\nimplementation = CPython\nuv = 0.9.0\nversion_info = 3.14.0\ninclude-system-site-packages = false\nprompt = hermes-agent\n",
            home.display()
        ),
    )
    .unwrap();
    std::fs::write(prefix.join("venv/Scripts/hermes.exe"), &bytes).unwrap();
    std::fs::write(prefix.join("bin/hermes.exe"), &bytes).unwrap();
    std::fs::write(
        sp.join("_hermes_agent.pth"),
        format!("{}\n", prefix.join("src").display()),
    )
    .unwrap();
    let f = python::discover_as(&prefix.join("bin/hermes.exe"), &Fake::default(), true);
    assert!(f.cannot_tell.is_empty(), "{:?}", f.cannot_tell);
    assert_eq!(f.venvs.len(), 1);
    assert!(
        f.base_homes.iter().all(|h| h.starts_with(prefix)),
        "{:?}",
        f.base_homes
    );
    assert!(
        f.install_dirs.iter().all(|h| h.starts_with(prefix)),
        "{:?}",
        f.install_dirs
    );
    assert!(f.missing.is_empty(), "{:?}", f.missing);
}

#[test]
fn windows_a_copied_launcher_that_is_not_the_same_file_can_t_be_told() {
    let bytes = trampoline();
    let cfg = "home = C:\\Python312\nversion_info = 3.12\n";
    let mut one_byte = bytes.clone();
    one_byte[150_000] ^= 1;
    let mut longer = bytes.clone();
    longer.push(0);
    for (why, cfg, original, copy) in [
        (
            "one byte different",
            Some(cfg),
            Some(one_byte.as_slice()),
            bytes.as_slice(),
        ),
        (
            "one byte longer",
            Some(cfg),
            Some(bytes.as_slice()),
            longer.as_slice(),
        ),
        (
            "no pyvenv.cfg",
            None,
            Some(bytes.as_slice()),
            bytes.as_slice(),
        ),
        ("no original", Some(cfg), None, bytes.as_slice()),
        (
            "a relocatable environment",
            Some("home = C:\\Python312\nrelocatable = true\n"),
            Some(bytes.as_slice()),
            bytes.as_slice(),
        ),
    ] {
        let (_d, launcher) = copied_layout(cfg, original, copy);
        let f = python::discover_as(&launcher, &Fake::default(), true);
        assert!(f.venvs.is_empty(), "{why}: {:?}", f.venvs);
        assert!(f.launcher_original.is_none(), "{why}");
        assert_eq!(f.cannot_tell.len(), 1, "{why}");
    }
    // No folders there at all.
    assert!(python::copied_launcher(Path::new("no-such-dir/bin/hermes.exe")).is_none());
}

/// The copy, its original and the environment are all checked for who can
/// change them (here with Unix modes, the Windows reading on): an
/// environment, or an original's folder, that anyone can change is refused.
#[cfg(unix)]
#[test]
fn windows_a_copied_launcher_s_environment_and_original_are_checked() {
    use std::os::unix::fs::PermissionsExt as _;
    let bytes = trampoline();
    let cfg = "version_info = 3.12\n";
    let check = |launcher: &Path| {
        check_program_limited_as(
            launcher,
            Kind::PythonLauncher,
            &Fake::default(),
            MAX_WALK_ENTRIES,
            MAX_WALK_TIME_RUNNING,
            true,
        )
    };
    let closed = |d: &Path| {
        for p in [d, &d.join("venv"), &d.join("venv/Scripts"), &d.join("bin")] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    };
    let (d, launcher) = copied_layout(Some(cfg), Some(&bytes), &bytes);
    closed(d.path());
    let r = check(&launcher);
    assert!(r.allows_new(), "{:?}", r.findings);
    // The environment open to anyone.
    std::fs::set_permissions(
        d.path().join("venv"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    assert_eq!(
        check(&launcher).worst().map(|f| f.problem),
        Some(Problem::Anyone)
    );
    // The original's folder open to anyone.
    closed(d.path());
    std::fs::set_permissions(
        d.path().join("venv").join("Scripts"),
        std::fs::Permissions::from_mode(0o777),
    )
    .unwrap();
    let r = check(&launcher);
    assert_eq!(r.worst().map(|f| f.problem), Some(Problem::Anyone));
    // Found by the original's own check (as the program), not only by the
    // environment's walk (Windows has none).
    assert!(
        r.findings.iter().any(|f| f.role == Role::Program
            && f.problem == Problem::Anyone
            && f.path.ends_with(Path::new("venv").join("Scripts"))),
        "{:?}",
        r.findings
    );
}

/// The edges of the copied-launcher rule: `relocatable = false` is
/// accepted; a `relocatable` line that is not plainly false refuses,
/// wherever it is and however the key is spelled; an original that is a
/// link, and a launcher over the size bound, can't be told.
#[test]
fn windows_a_copied_launcher_s_edges() {
    let bytes = trampoline();
    let accepted = |cfg: &str| {
        let (_d, launcher) = copied_layout(Some(cfg), Some(&bytes), &bytes);
        python::copied_launcher(&std::fs::canonicalize(&launcher).unwrap()).is_some()
    };
    assert!(accepted("home = C:\\Python312\nrelocatable = false\n"));
    assert!(accepted("home = C:\\Python312\nRelocatable = False\n"));
    for cfg in [
        "relocatable = false\nrelocatable = true\n",
        "Relocatable = True\n",
        "relocatable=1\n",
        "  RELOCATABLE =  yes\n",
    ] {
        assert!(!accepted(cfg), "{cfg:?}");
    }
    // Over the bound: not read, can't tell.
    let (d, launcher) = copied_layout(Some("version_info = 3.12\n"), Some(&bytes), &bytes);
    let original = d.path().join("venv").join("Scripts").join("hermes.exe");
    for f in [&launcher, &original] {
        std::fs::File::options()
            .write(true)
            .open(f)
            .unwrap()
            .set_len(17 * 1024 * 1024)
            .unwrap();
    }
    assert!(python::copied_launcher(&std::fs::canonicalize(&launcher).unwrap()).is_none());
    // An original that is a link (Unix: no privilege needed to make one).
    #[cfg(unix)]
    {
        let (d, launcher) = copied_layout(Some("version_info = 3.12\n"), None, &bytes);
        let elsewhere = d.path().join("elsewhere.exe");
        std::fs::write(&elsewhere, &bytes).unwrap();
        std::os::unix::fs::symlink(
            &elsewhere,
            d.path().join("venv").join("Scripts").join("hermes.exe"),
        )
        .unwrap();
        assert!(python::copied_launcher(&std::fs::canonicalize(&launcher).unwrap()).is_none());
    }
}

/// A real Windows junction (`mklink /J`, no special rights needed) in
/// place of `venv`, or of `venv\Scripts`: the copied-launcher rule follows
/// nothing unexpected, so each is "can't tell" (#1342, review of 1367).
/// The junction itself works (the files are readable through it), so the
/// refusal is the rule's, not a broken link's.
#[cfg(windows)]
#[test]
fn windows_a_junction_for_venv_or_scripts_can_t_be_told() {
    let junction = |link: &Path, target: &Path| {
        let root = std::env::var_os("SystemRoot").unwrap();
        let out = std::process::Command::new(PathBuf::from(&root).join(r"System32\cmd.exe"))
            .env_clear()
            .env("SystemRoot", &root)
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J: {out:?}");
    };
    let bytes = trampoline();
    let cfg = "version_info = 3.12\n";
    // `venv` a junction to the real environment.
    let (d, launcher) = copied_layout(Some(cfg), Some(&bytes), &bytes);
    let elsewhere = d.path().join("real-venv");
    std::fs::rename(d.path().join("venv"), &elsewhere).unwrap();
    junction(&d.path().join("venv"), &elsewhere);
    assert!(d.path().join("venv").join("pyvenv.cfg").is_file());
    let f = python::discover_as(&launcher, &Fake::default(), true);
    assert!(f.venvs.is_empty(), "venv as a junction: {:?}", f.venvs);
    assert!(f.launcher_original.is_none());
    // `venv\Scripts` a junction to the real Scripts folder.
    let (d, launcher) = copied_layout(Some(cfg), Some(&bytes), &bytes);
    let scripts = d.path().join("venv").join("Scripts");
    let elsewhere = d.path().join("real-scripts");
    std::fs::rename(&scripts, &elsewhere).unwrap();
    junction(&scripts, &elsewhere);
    assert!(scripts.join("hermes.exe").is_file());
    let f = python::discover_as(&launcher, &Fake::default(), true);
    assert!(f.venvs.is_empty(), "Scripts as a junction: {:?}", f.venvs);
    assert!(f.launcher_original.is_none());
}

/// #1351: the check of an `openclaw` program, its package folder and the
/// Node.js it runs on.
#[cfg(unix)]
mod openclaw_check {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use super::super::openclaw::{self as oc, Shape};
    use super::super::*;
    use super::Fake;

    fn mode(p: &Path, m: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    }

    fn write(p: &Path, text: &str, m: u32) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
        mode(p, m);
    }

    /// npm's global layout under a folder of the test's own: `bin/node`,
    /// `bin/openclaw` a link to `lib/node_modules/openclaw/openclaw.mjs`
    /// (`#!/usr/bin/env node`), with a dependency inside the package.
    struct Npm {
        _dir: tempfile::TempDir,
        root: PathBuf,
        bin: PathBuf,
        node: PathBuf,
        package: PathBuf,
    }

    fn npm() -> Npm {
        let d = tempfile::tempdir().unwrap();
        mode(d.path(), 0o700);
        let root = std::fs::canonicalize(d.path()).unwrap();
        let package = root.join("lib/node_modules/openclaw");
        write(
            &package.join("package.json"),
            r#"{"name":"openclaw"}"#,
            0o644,
        );
        write(
            &package.join("openclaw.mjs"),
            "#!/usr/bin/env node\n",
            0o755,
        );
        write(&package.join("node_modules/dep/index.js"), "", 0o644);
        let node = root.join("bin/node");
        write(&node, "", 0o755);
        let bin = root.join("bin/openclaw");
        std::os::unix::fs::symlink("../lib/node_modules/openclaw/openclaw.mjs", &bin).unwrap();
        Npm {
            _dir: d,
            root,
            bin,
            node,
            package,
        }
    }

    fn check_with(bin: &Path, node: Option<&Path>, host: &Fake) -> (Shape, Report) {
        let shape = oc::shape(bin);
        let found = oc::discover(bin, shape, node);
        let r = check_found(bin, &found, host, MAX_WALK_ENTRIES, MAX_WALK_TIME);
        (shape, r)
    }

    fn check(bin: &Path, node: Option<&Path>) -> (Shape, Report) {
        check_with(bin, node, &Fake::default())
    }

    fn node_alone(node: &Path) -> Report {
        check_found(
            node,
            &python::Found::default(),
            &Fake::default(),
            MAX_WALK_ENTRIES,
            MAX_WALK_TIME,
        )
    }

    fn problems(r: &Report) -> Vec<Problem> {
        r.findings.iter().map(|f| f.problem).collect()
    }

    #[test]
    fn an_npm_install_in_the_users_folder_passes() {
        let n = npm();
        let (shape, r) = check(&n.bin, Some(&n.node));
        assert_eq!(shape, Shape::EnvNode);
        assert!(r.allows_new(), "{:?}", r.findings);
        assert!(
            r.checked_roots.contains(&n.package),
            "{:?}",
            r.checked_roots
        );
        assert!(r.entries_walked >= 3, "the package is walked");
        assert!(node_alone(&n.node).allows_new());
    }

    #[test]
    fn what_anyone_can_change_is_refused_for_every_setup() {
        // An entry deep in the package, the Node.js, the package folder, the
        // folder of the link.
        type Case = (&'static str, fn(&Npm) -> PathBuf, u32);
        let cases: [Case; 4] = [
            (
                "dependency",
                |n| n.package.join("node_modules/dep/index.js"),
                0o666,
            ),
            ("node", |n| n.node.clone(), 0o777),
            ("package", |n| n.package.clone(), 0o777),
            ("link folder", |n| n.root.join("bin"), 0o777),
        ];
        for (what, at, m) in cases {
            let n = npm();
            mode(&at(&n), m);
            let (_, r) = check(&n.bin, Some(&n.node));
            assert!(
                problems(&r).contains(&Problem::Anyone),
                "{what}: {:?}",
                r.findings
            );
            assert!(!r.allows_new() && !r.allows_running_when(false), "{what}");
        }
        // The Node.js checked by itself (the search's way).
        let n = npm();
        mode(&n.node, 0o777);
        assert!(problems(&node_alone(&n.node)).contains(&Problem::Anyone));
    }

    #[test]
    fn a_group_with_others_is_grey() {
        let n = npm();
        mode(&n.root.join("bin"), 0o775);
        let others = Fake {
            group: Some(false),
            ..Fake::default()
        };
        let (_, r) = check_with(&n.bin, Some(&n.node), &others);
        assert!(
            !r.findings.is_empty() && problems(&r).iter().all(|p| *p == Problem::Group),
            "{:?}",
            r.findings
        );
        assert!(!r.allows_new());
        assert!(r.allows_running_when(false) && !r.allows_running_when(true));
    }

    #[test]
    fn a_program_started_as_itself_is_checked_as_a_file() {
        let n = npm();
        let wrapper = n.root.join("state/bin/openclaw");
        write(
            &wrapper,
            "#!/bin/sh\nexec /x/bun /x/openclaw.mjs \"$@\"\n",
            0o755,
        );
        let (shape, r) = check(&wrapper, None);
        assert_eq!(shape, Shape::Other);
        assert!(r.allows_new(), "{:?}", r.findings);
        assert!(r.checked_roots.is_empty(), "nothing it names is followed");
        mode(&wrapper, 0o777);
        assert!(problems(&check(&wrapper, None).1).contains(&Problem::Anyone));
    }
}

/// #1383: a refusal is logged with each finding's code, role and path, so
/// one can tell which folder gave it (`Display` alone leaves the path out).
#[test]
fn a_refusal_names_each_finding_with_its_code_role_and_path() {
    let mut r = Report::default();
    r.add(
        Problem::CannotTell,
        Role::BaseInterpreter,
        Path::new(r"C:\Users\a\py"),
    );
    r.add(Problem::Anyone, Role::Program, Path::new(r"C:\hermes"));
    r.sort();
    let lines = r.refusal_lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[0],
        r"program_anyone_can_change: anyone using this computer can change it (the program or a folder above it): C:\hermes"
    );
    assert!(lines[1].starts_with("program_cannot_tell: "), "{lines:?}");
    assert!(lines[1].contains("the Python it is built on"), "{lines:?}");
    assert!(lines[1].ends_with(r"C:\Users\a\py"), "{lines:?}");
    // The words that travel still hold no path.
    assert!(!r.findings[0].to_string().contains("hermes"));
    assert_eq!(Report::default().refusal_lines().len(), 0);
}

/// #1383: the REAL check, on the layout `install-hermes.sh` makes on
/// Windows (`bin\hermes.exe` a copy of `venv\Scripts\hermes.exe`, `home` in
/// `pyvenv.cfg` a real junction `cpython-3.14` to `cpython-3.14.10` in the
/// prefix's own `.uv-python`), put under this account's own profile
/// (`%USERPROFILE%`, owned and listed as Windows made it). It prints the
/// owner and list of every folder the check reads and every finding with
/// its path, then asserts there is none: the same folders as a person's
/// own Hermes in a default Windows profile.
#[cfg(windows)]
#[test]
fn windows_the_real_check_of_an_install_hermes_layout_in_the_profile() {
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE"));
    let base = tempfile::Builder::new()
        .prefix("batonly-1383-")
        .tempdir_in(&profile)
        .unwrap();
    let prefix = base.path().join("hermes-pinned");
    let uv = prefix.join(".uv-python");
    let real = uv.join("cpython-3.14.10-windows-x86_64-none");
    let link = uv.join("cpython-3.14-windows-x86_64-none");
    std::fs::create_dir_all(real.join("Lib")).unwrap();
    std::fs::create_dir_all(prefix.join("venv").join("Scripts")).unwrap();
    std::fs::create_dir_all(prefix.join("venv").join("Lib").join("site-packages")).unwrap();
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    let root = std::env::var_os("SystemRoot").unwrap();
    let out = std::process::Command::new(PathBuf::from(&root).join(r"System32\cmd.exe"))
        .env_clear()
        .env("SystemRoot", &root)
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .output()
        .unwrap();
    assert!(out.status.success(), "mklink /J: {out:?}");
    let bytes = trampoline();
    std::fs::write(
        prefix.join("venv").join("pyvenv.cfg"),
        format!(
            "home = {}\nimplementation = CPython\nuv = 0.13.14\nversion_info = 3.14\ninclude-system-site-packages = false\nprompt = hermes-agent\n",
            link.display()
        ),
    )
    .unwrap();
    std::fs::write(prefix.join("venv/Scripts/hermes.exe"), &bytes).unwrap();
    std::fs::write(prefix.join("bin/hermes.exe"), &bytes).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let host = System {
        scratch: scratch.path(),
    };
    // What the check reads, as it reads it.
    for p in [
        prefix.join("bin").join("hermes.exe"),
        prefix.join("bin"),
        prefix.clone(),
        profile.clone(),
        profile.parent().unwrap().to_path_buf(),
        PathBuf::from(r"C:\"),
        link.clone(),
        real.clone(),
    ] {
        eprintln!(
            "{}\n  owner: {:?}\n  dacl:  {:?}",
            p.display(),
            host.owner_sid(&p),
            host.dacl(&p)
        );
    }
    eprintln!("me: {:?}", host.my_sid());
    let report = check_program(
        &prefix.join("bin").join("hermes.exe"),
        Kind::PythonLauncher,
        scratch.path(),
        MAX_WALK_TIME,
    );
    let said: Vec<String> = report
        .findings
        .iter()
        .map(|f| format!("{f}: {}", f.path.display()))
        .collect();
    assert!(said.is_empty(), "findings:\n{}", said.join("\n"));
}

/// #1383, Tess's real `icacls /save` lists (collect9): the ordinary account
/// (RID 1002) and the built-in Administrator, renamed (RID 500), whose own
/// entry `icacls` writes as the alias `LA`, not as its SID. The capability
/// entry holds a hex mask `0x100020` (SYNCHRONIZE | EXECUTE).
const TESS_CAP: &str = "S-1-15-3-65536-599108337-2355189375-1353122160-3480128286-3345335107-485756383-4087318168-230526575";
const TESS_USER: &str = "S-1-5-21-1340243669-334412012-1985863246-1002";
const TESS_ADMIN: &str = "S-1-5-21-1340243669-334412012-1985863246-500";

fn tess_real_chain(own: &str) -> Vec<win::Read> {
    let home =
        format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{own})(A;;0x100020;;;{TESS_CAP})");
    let folder = format!("D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{own})");
    let file = format!("D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{own})");
    let owner = || Ok(own.to_owned());
    vec![
        (owner(), Ok(file)),
        (owner(), Ok(folder.clone())),
        (owner(), Ok(folder)),
        (Ok("S-1-5-18".to_owned()), Ok(home)),
        (Ok("S-1-5-18".to_owned()), Ok(c_users_saved())),
        (
            Ok(win::TRUSTED_INSTALLER.to_owned()),
            Ok(C_ROOT_SAVED.to_owned()),
        ),
    ]
}

#[test]
fn windows_tess_s_real_lists_of_the_ordinary_account_give_no_finding() {
    let chain = tess_real_chain(TESS_USER);
    assert_eq!(win::judge_chain(&chain, TESS_USER, true, true), vec![]);
}

#[test]
fn windows_tess_s_real_lists_of_the_built_in_administrator_give_no_finding() {
    // `icacls /save` writes the account's own entry as `LA`.
    let admin = |o: &str| (Ok(TESS_ADMIN.to_owned()), Ok(o.to_owned()));
    let home =
        format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;LA)(A;;0x100020;;;{TESS_CAP})");
    let folder = "D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;LA)";
    let file = "D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;LA)";
    let mut chain = vec![admin(file), admin(folder), admin(folder)];
    chain.push((Ok("S-1-5-18".to_owned()), Ok(home)));
    chain.push((Ok("S-1-5-18".to_owned()), Ok(c_users_saved())));
    chain.push((
        Ok(win::TRUSTED_INSTALLER.to_owned()),
        Ok(C_ROOT_SAVED.to_owned()),
    ));
    assert_eq!(win::judge_chain(&chain, TESS_ADMIN, true, true), vec![]);
    // `LA` is not another RID-500 account's for anyone else: the ordinary
    // account, or another administrator, seeing it is another account.
    assert_eq!(win::leaf(file, TESS_USER, false), Some(Problem::Group));
    assert_eq!(
        win::leaf(file, "S-1-5-21-1-2-3-1001", false),
        Some(Problem::Group)
    );
    // Any other alias or SID that can write is still refused for the
    // administrator, and the hex mask of the capability entry only counts
    // when it holds a write bit.
    for other in ["LG", "AU", "S-1-5-21-1340243669-334412012-1985863246-1002"] {
        let l = format!("D:(A;OICI;FA;;;SY)(A;OICI;FA;;;{other})");
        assert!(win::leaf(&l, TESS_ADMIN, true).is_some(), "{other}");
    }
    for (mask, refused) in [("0x100020", false), ("0x100022", true), ("0x110020", true)] {
        let l = format!("D:(A;OICI;FA;;;SY)(A;;{mask};;;{TESS_CAP})");
        assert_eq!(win::leaf(&l, TESS_ADMIN, true).is_some(), refused, "{mask}");
    }
}

/// The bytes `icacls /save` wrote for Tess's files: UTF-16 LE, the name
/// line, the `D:` line, CRLF.
#[test]
fn windows_tess_s_saved_files_are_read_whole() {
    let bytes = |name: &str, d: &str| -> Vec<u8> {
        format!("{name}\r\n{d}\r\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    for (name, d) in [
        (
            "hermes.exe",
            format!("D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{TESS_USER})"),
        ),
        (
            "tuser",
            format!(
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{TESS_USER})(A;;0x100020;;;{TESS_CAP})"
            ),
        ),
    ] {
        let got = crate::neutral_path::icacls_saved_dacl(&bytes(name, &d)).unwrap();
        assert_eq!(got, d);
        assert_eq!(win::leaf(&got, TESS_USER, true), None, "{name}");
    }
}

/// #1383, Tess's fresh Windows 11 Pro N 24H2 (build 26100), the ordinary
/// account `tuser` (RID 1000): the security descriptors of `C:\Users` and
/// `C:\Users\tuser` exactly as Windows gave them (owner, group and DACL in
/// SDDL), each owned by SYSTEM, with the capability entries Windows can't
/// name, and the inherit-only `GXGR` of Everyone and Users.
const TESS2_USER: &str = "S-1-5-21-3557209847-2219206658-3998830519-1000";
const TESS2_C_USERS: &str = "O:SYG:SYD:PAI(A;OICIIO;GXGR;;;WD)(A;;0x1200a9;;;WD)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;BU)(A;OICIIO;GXGR;;;BU)(A;;0x100021;;;S-1-15-3-65536-4045685566-1323397456-4055816110-285687253-194181-4019357623-1925838800-191844675)";
const TESS2_HOME: &str = "O:SYG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-3557209847-2219206658-3998830519-1000)(A;;0x100020;;;S-1-15-3-65536-599108337-2355189375-1353122160-3480128286-3345335107-485756383-4087318168-230526575)";
const TESS2_PINNED: &str = "O:S-1-5-21-3557209847-2219206658-3998830519-1000G:S-1-5-21-3557209847-2219206658-3998830519-513D:(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;OICIID;FA;;;S-1-5-21-3557209847-2219206658-3998830519-1000)";
const TESS2_EXE: &str = "O:S-1-5-21-3557209847-2219206658-3998830519-1000G:S-1-5-21-3557209847-2219206658-3998830519-513D:(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;FA;;;S-1-5-21-3557209847-2219206658-3998830519-1000)";

/// The chain the check reads for `C:\Users\tuser\hermes-pinned\bin\hermes.exe`
/// on that machine: the file, `bin`, `hermes-pinned`, `C:\Users\tuser`,
/// `C:\Users`, `C:\`.
fn tess2_chain() -> Vec<win::Read> {
    let own = || Ok(TESS2_USER.to_owned());
    let system = || Ok("S-1-5-18".to_owned());
    vec![
        (own(), Ok(TESS2_EXE.to_owned())),
        (own(), Ok(TESS2_PINNED.to_owned())),
        (own(), Ok(TESS2_PINNED.to_owned())),
        (system(), Ok(TESS2_HOME.to_owned())),
        (system(), Ok(TESS2_C_USERS.to_owned())),
        (
            Ok(win::TRUSTED_INSTALLER.to_owned()),
            Ok(C_ROOT_SAVED.to_owned()),
        ),
    ]
}

/// The whole judge, as `tuser`, over those descriptors: no finding, for the
/// program (a file) and for a folder in the same place (its environment,
/// install folder or Python), with the full rule on the entry. So what
/// Windows holds for these folders passes; Tess's refusal came from the
/// text `icacls /save` writes for `C:\Users` ([`TESS2_SAVED`]), not from
/// these lists.
#[test]
fn windows_tess_s_ordinary_account_chain_from_the_real_descriptors_gives_no_finding() {
    let chain = tess2_chain();
    assert_eq!(win::judge_chain(&chain, TESS2_USER, true, true), vec![]);
    assert_eq!(
        win::judge_chain(&chain[1..], TESS2_USER, true, false),
        vec![]
    );
    assert_eq!(
        win::judge_chain(&chain[1..], TESS2_USER, false, false),
        vec![]
    );
    // Each folder above, and the next one down, on its own.
    assert_eq!(
        win::replaceable(C_ROOT_SAVED, TESS2_C_USERS, TESS2_USER),
        None
    );
    assert_eq!(
        win::replaceable(TESS2_C_USERS, TESS2_HOME, TESS2_USER),
        None
    );
    assert_eq!(win::replaceable(TESS2_HOME, TESS2_PINNED, TESS2_USER), None);
    // For anyone else, `C:\Users\tuser` is tuser's: another account.
    assert_eq!(
        win::leaf(
            TESS2_HOME,
            "S-1-5-21-3557209847-2219206658-3998830519-1001",
            true
        ),
        Some(Problem::Group)
    );
}

/// An entry for a SID nobody can name (a capability SID, or an account SID
/// Windows can't look up) that can only traverse, execute, read or
/// synchronize does not stop the check; the same SID with any right that
/// writes, deletes, or changes the rights or the owner (generic write and
/// all included) is refused, in the full rule and in the narrow one.
#[test]
fn windows_an_unnamed_sid_is_harmless_only_while_its_entry_cannot_write() {
    let cap = "S-1-15-3-65536-599108337-2355189375-1353122160-3480128286-3345335107-485756383-4087318168-230526575";
    let unknown = "S-1-5-21-1111111111-2222222222-3333333333-4444";
    for sid in [cap, unknown] {
        let home = |rights: &str| {
            format!(
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{TESS2_USER})(A;;{rights};;;{sid})"
            )
        };
        // Only traverse, execute, read, synchronize: nothing.
        for rights in [
            "0x100020", "0x100021", "0x1200a9", "FR", "FX", "GRGX", "RC", "WP", "0x20000",
        ] {
            let h = home(rights);
            assert_eq!(win::leaf(&h, TESS2_USER, true), None, "{sid} {rights}");
            assert_eq!(
                win::replaceable(&h, TESS2_PINNED, TESS2_USER),
                None,
                "{sid} {rights}"
            );
            assert_eq!(
                win::replaceable(TESS2_C_USERS, &h, TESS2_USER),
                None,
                "{sid} {rights}"
            );
        }
        // Any right that writes: refused as another account by the full
        // rule, never passed.
        for rights in [
            "0x100022",
            "0x100024",
            "0x100030",
            "0x100060",
            "0x100120",
            "0x110020",
            "0x140020",
            "0x180020",
            "0x10000000",
            "0x40000000",
            "FA",
            "FW",
            "GA",
            "GW",
            "SD",
            "WD",
            "WO",
            "DT",
            "DC",
            "LC",
            "RP",
            "CR",
        ] {
            let h = home(rights);
            assert_eq!(
                win::leaf(&h, TESS2_USER, true),
                Some(Problem::Group),
                "{sid} {rights}"
            );
        }
        // The narrow rule: as the folder above, a right to delete a child
        // (`DT`), change its rights or owner, or all rights; as the entry
        // below, a right to delete it (`SD`), change its rights or owner,
        // or all rights. Each is refused.
        let both = ["0x140020", "0x180020", "0x10000000", "FA", "GA", "WD", "WO"];
        for rights in both.iter().chain(&["0x100060", "DT"]) {
            assert_eq!(
                win::replaceable(&home(rights), TESS2_PINNED, TESS2_USER),
                Some(Problem::Group),
                "{sid} {rights} as the folder"
            );
        }
        for rights in both.iter().chain(&["0x110020", "SD"]) {
            assert_eq!(
                win::replaceable(TESS2_C_USERS, &home(rights), TESS2_USER),
                Some(Problem::Group),
                "{sid} {rights} as the entry"
            );
        }
    }
}

/// #1383, the files `icacls /save` wrote as `tuser` (not elevated, medium
/// integrity, in the app's own desktop session) on Tess's fresh Windows 11
/// Pro N 24H2, each exit 0: name line, `D:` line, CRLF, UTF-16 LE with no
/// mark; their lengths are those of her hex dumps. `C:\Users`'s line ends
/// `S:AINO_ACCESS_CONTROL` (a null SACL, auto-inherited): before the fix
/// that S part was not read as one, so the whole line was "cannot tell",
/// and as it is read twice (for `C:\Users` under `C:\`, and as the folder
/// above `C:\Users\tuser`) both folders were refused, under every role.
const TESS2_SAVED: [(&str, &str, usize); 4] = [
    (
        "",
        "D:(A;;0x1000a1;;;S-1-15-3-65536-1888954469-739942743-1668119174-2468466756-4239452838-1296943325-355587736-700089176)(A;;LC;;;AU)(A;OICIIO;SDGXGWGR;;;AU)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)S:PAI(ML;OINPIO;NW;;;HI)",
        470,
    ),
    (
        "Users",
        "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a9;;;BU)(A;OICIIO;GXGR;;;BU)(A;;0x1200a9;;;WD)(A;OICIIO;GXGR;;;WD)(A;;0x100021;;;S-1-15-3-65536-4045685566-1323397456-4055816110-285687253-194181-4019357623-1925838800-191844675)S:AINO_ACCESS_CONTROL",
        510,
    ),
    (
        "tuser",
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-3557209847-2219206658-3998830519-1000)(A;;0x100020;;;S-1-15-3-65536-599108337-2355189375-1353122160-3480128286-3345335107-485756383-4087318168-230526575)",
        438,
    ),
    (
        "hermes-pinned",
        "D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-3557209847-2219206658-3998830519-1000)",
        222,
    ),
];

/// Each of [`TESS2_SAVED`] as the check reads it: the bytes, then
/// [`crate::neutral_path::icacls_saved_dacl`].
fn tess2_read(i: usize) -> String {
    let (name, d, len) = TESS2_SAVED[i];
    let bytes: Vec<u8> = format!("{name}\r\n{d}\r\n")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(bytes.len(), len, "{name}");
    let got = crate::neutral_path::icacls_saved_dacl(&bytes).unwrap();
    assert_eq!(got, d);
    got
}

#[test]
fn windows_tess_s_saved_files_as_tuser_give_no_finding() {
    let [root, users, home, pinned] = [0, 1, 2, 3].map(tess2_read);
    // The failing step: `C:\Users`'s null SACL after its entries.
    assert!(crate::neutral_path::sacl_is_well_formed(
        "S:AINO_ACCESS_CONTROL"
    ));
    assert_eq!(
        win::others_hold(&users, TESS2_USER, win::REPLACE_SELF, Applies::OnSelf),
        None
    );
    assert_eq!(
        win::others_hold(&users, TESS2_USER, win::REPLACE_CHILD, Applies::OnSelf),
        None
    );
    assert_eq!(win::replaceable(&root, &users, TESS2_USER), None);
    assert_eq!(win::replaceable(&users, &home, TESS2_USER), None);
    assert_eq!(win::replaceable(&home, &pinned, TESS2_USER), None);
    // A null SACL with anything else after it is not cut off: "cannot tell".
    for bad in [
        "S:AINO_ACCESS_CONTROL(A;;FA;;;WD)",
        "S:AINO_ACCESS_CONTROLx",
        "S:XNO_ACCESS_CONTROL",
    ] {
        let line = users.replace("S:AINO_ACCESS_CONTROL", bad);
        assert_eq!(
            win::others_hold(&line, TESS2_USER, win::REPLACE_SELF, Applies::OnSelf),
            Some(Problem::CannotTell),
            "{bad}"
        );
    }
    // The whole chain of `hermes-pinned\bin\hermes.exe`, owners as her
    // probe read them (SYSTEM for `C:\Users` and her folder).
    let own = || Ok(TESS2_USER.to_owned());
    let system = || Ok("S-1-5-18".to_owned());
    let chain: Vec<win::Read> = vec![
        (own(), Ok(TESS2_EXE.to_owned())),
        (own(), Ok(pinned.clone())),
        (own(), Ok(pinned.clone())),
        (system(), Ok(home)),
        (system(), Ok(users.clone())),
        (Ok(win::TRUSTED_INSTALLER.to_owned()), Ok(root.clone())),
    ];
    assert_eq!(win::judge_chain(&chain, TESS2_USER, true, true), vec![]);
    assert_eq!(
        win::judge_chain(&chain[1..], TESS2_USER, true, false),
        vec![]
    );
    // A real writer on `C:\Users` is still refused with the null SACL
    // after it: Everyone, another account, or a SID nobody can name.
    for (who, refused) in [
        ("WD", Problem::Anyone),
        (
            "S-1-5-21-3557209847-2219206658-3998830519-1001",
            Problem::Group,
        ),
        ("S-1-15-3-65536-1-2-3", Problem::Group),
    ] {
        // (`writable` is `C:\Users` here; under it, `pinned` stands for any
        // entry.)
        let writable = users.replace(
            "S:AINO_ACCESS_CONTROL",
            &format!("(A;;FA;;;{who})S:AINO_ACCESS_CONTROL"),
        );
        assert_eq!(
            win::replaceable(&writable, &pinned, TESS2_USER),
            Some(refused),
            "{who}"
        );
        assert_eq!(
            win::replaceable(&root, &writable, TESS2_USER),
            Some(refused),
            "{who}"
        );
    }
}

/// Claude Code program trust: a native binary or a Node script with Node
/// resolved and its npm package walked, ownership and permissions checked,
/// links followed, and a content hash kept for the per-use comparison.
#[cfg(unix)]
mod claude_check {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use super::super::claude::{self, Candidate};
    use super::super::*;
    use super::Fake;

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn write_file(p: &Path, bytes: &[u8], mode: u32) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn link(target: &Path, at: &Path) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, at).unwrap();
    }

    /// The official installer's layout under a fresh home:
    /// `~/.local/bin/claude` -> `~/.local/share/claude/versions/v/claude`.
    fn official(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let home = dir.join("home");
        let real = home.join(".local/share/claude/versions/2.1.358/claude");
        write_file(&real, b"\x7fELF\x02\x01\x01\0not signed, just bytes", 0o755);
        let bin = home.join(".local/bin/claude");
        link(&real, &bin);
        (home, real, bin)
    }

    /// npm's global layout: `bin/claude` -> package `cli.js`
    /// (`#!/usr/bin/env node`), `bin/node`, package.json and a dependency.
    fn npm(dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let home = dir.join("home");
        let prefix = home.join(".npm-global");
        let pkg = prefix.join("lib/node_modules/@anthropic-ai/claude-code");
        write_file(
            &pkg.join("package.json"),
            br#"{"name":"@anthropic-ai/claude-code","version":"2.1.358"}"#,
            0o644,
        );
        let script = pkg.join("cli.js");
        write_file(&script, b"#!/usr/bin/env node\n// claude code\n", 0o755);
        write_file(
            &pkg.join("node_modules/dep/index.js"),
            b"module.exports=1;",
            0o644,
        );
        let node = prefix.join("bin/node");
        write_file(&node, b"#!/bin/sh\nexit 0\n", 0o755);
        let bin = prefix.join("bin/claude");
        link(
            Path::new("../lib/node_modules/@anthropic-ai/claude-code/cli.js"),
            &bin,
        );
        (home, pkg, script, node, bin)
    }

    fn check(bin: &Path, host: &Fake, max_entries: usize) -> ClaudeTrust {
        check_claude_limited(bin, host, max_entries, MAX_WALK_TIME)
    }

    #[test]
    fn official_installer_native_binary_is_trusted_and_hashed() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (_home, real, bin) = official(&root);
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.shape, claude::Shape::NativeBinary);
        assert_eq!(t.node, None);
        assert_eq!(t.package, None);
        // The link was followed to the real file and the link's folder was
        // checked; the hash is of the real file's bytes.
        let h = t.hash.as_ref().expect("hash");
        assert_eq!(h.program, std::fs::canonicalize(&real).unwrap());
        assert_eq!(h.sha256.len(), 64);
        assert!(h.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(h.node, None);
        // Not signed or notarised: this checks who can change it and that
        // its bytes changed, not that Anthropic made it.
        write_file(
            &real,
            b"\x7fELF\x02\x01\x01\0another unsigned binary",
            0o755,
        );
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new());
        assert_ne!(t.hash.unwrap().sha256, h.sha256);
    }

    #[test]
    fn npm_node_script_is_trusted_with_node_resolved_and_package_walked() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (home, pkg, script, node, bin) = npm(&root);
        let marker = root.join("executed-marker");
        write_file(
            &node,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()).as_bytes(),
            0o755,
        );
        write_file(&home.join(".claude/settings.json"), b"{}", 0o600);
        write_file(&home.join(".claude.json"), b"{}", 0o600);
        let before = std::fs::read(home.join(".claude/settings.json")).unwrap();
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.shape, claude::Shape::EnvNode);
        assert_eq!(
            t.node.as_deref(),
            Some(node.as_path()),
            "Node beside the launcher is resolved"
        );
        assert_eq!(t.package.as_deref(), Some(pkg.as_path()));
        assert!(
            t.report.checked_roots.contains(&pkg),
            "{:?}",
            t.report.checked_roots
        );
        let h = t.hash.as_ref().expect("hash");
        assert_eq!(h.program, std::fs::canonicalize(&script).unwrap());
        assert_eq!(h.node.as_deref(), Some(node.as_path()));
        assert!(h.node_sha256.as_ref().is_some_and(|s| s.len() == 64));
        // Nothing ran (not the script, not Node), and the owner's sign-in
        // and settings were neither needed nor touched.
        assert!(!marker.exists(), "the trust check ran Node");
        assert_eq!(
            std::fs::read(home.join(".claude/settings.json")).unwrap(),
            before
        );
        // A dependency file that anyone can change is found by the walk.
        write_file(
            &pkg.join("node_modules/dep/index.js"),
            b"module.exports=2;",
            0o666,
        );
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::Anyone);
        assert_eq!(t.report.worst().unwrap().role, Role::InstallFolder);
    }

    #[test]
    fn node_can_come_from_the_system_folders_and_must_be_there() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (_home, pkg, script, _node, bin) = npm(&root);
        // Remove the Node beside the program; put one only in a host folder.
        std::fs::remove_file(root.join("home/.npm-global/bin/node")).unwrap();
        let sys = root.join("sys/bin");
        let node = sys.join("node");
        write_file(&node, b"#!/bin/sh\nexit 0\n", 0o755);
        let host = Fake {
            path: vec![sys],
            ..Fake::default()
        };
        let t = check(&bin, &host, MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.node.as_deref(), Some(node.as_path()));
        // With no Node anywhere the script can't be checked: "can't tell".
        let host = Fake {
            path: Vec::new(),
            ..Fake::default()
        };
        let t = check(&bin, &host, MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::CannotTell);
        assert_eq!(t.report.worst().unwrap().role, Role::Interpreter);
        let _ = (pkg, script);
    }

    #[test]
    fn an_npm_tree_too_large_for_the_walk_limit_is_refused_and_says_so() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (_home, pkg, _script, _node, bin) = npm(&root);
        for i in 0..40 {
            write_file(&pkg.join(format!("lib/m{i}.js")), b"x", 0o644);
        }
        let t = check(&bin, &Fake::default(), 10);
        assert!(!t.allows_new());
        let worst = t.report.worst().unwrap();
        assert_eq!(worst.problem, Problem::TooLarge);
        assert_eq!(worst.role, Role::InstallFolder);
        let line = t.report.refusal_lines().join("\n");
        assert!(line.contains("program_tree_too_large"), "{line}");
        assert!(line.contains("too many entries"), "{line}");
        assert!(t.hash.is_none());
    }

    #[test]
    fn modified_program_is_rechecked_before_a_card() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let (_home, real, bin) = official(&root);
        let mut t = check_claude(&bin, &scratch, MAX_WALK_TIME);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        let old_hash = t.hash.clone().unwrap();
        // Same bytes before the card: no re-check needed, still allowed.
        assert!(t.before_card(&scratch, MAX_WALK_TIME));
        assert_eq!(t.hash.as_ref(), Some(&old_hash));
        // Different bytes: checked again; a safe new build is allowed and
        // its new hash is kept.
        write_file(&real, b"\x7fELF\x02\x01\x01\0changed safely", 0o755);
        assert!(t.before_card(&scratch, MAX_WALK_TIME));
        let new_hash = t.hash.clone().unwrap();
        assert_ne!(new_hash.sha256, old_hash.sha256);
        assert!(t.allows_new());
        // Changed to bytes anyone can change: refused before it serves.
        write_file(&real, b"\x7fELF\x02\x01\x01\0changed badly", 0o666);
        assert!(!t.before_card(&scratch, MAX_WALK_TIME));
        assert_eq!(t.report.worst().unwrap().problem, Problem::Anyone);
        assert!(t.hash.is_none());
        // Removed before the card: refused as missing.
        std::fs::remove_file(&real).unwrap();
        assert!(!t.before_card(&scratch, MAX_WALK_TIME));
        assert_eq!(t.report.worst().unwrap().problem, Problem::Missing);
    }

    #[test]
    fn symlink_escape_to_an_untrusted_folder_is_refused() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (_home, real, bin) = official(&root);
        let outside = root.join("outside");
        write_file(&outside.join("claude"), b"\x7fELF\x02\x01\x01\0evil", 0o755);
        std::fs::remove_file(&bin).unwrap();
        link(&outside.join("claude"), &bin);
        // The destination folder is open to everyone.
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o777)).unwrap();
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::Anyone);
        // The link's own folder is open to everyone.
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link_dir = bin.parent().unwrap();
        std::fs::set_permissions(link_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert!(
            t.report
                .findings
                .iter()
                .any(|f| f.problem == Problem::Anyone && f.role == Role::Link),
            "{:?}",
            t.report.findings
        );
        let _ = real;
    }

    #[test]
    fn wrong_owner_and_untrusted_locations_are_refused() {
        let dir = tree();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (_home, _real, bin) = official(&root);
        let other = Fake {
            owner: Some(4242),
            ..Fake::default()
        };
        let trust = check(&bin, &other, MAX_WALK_ENTRIES);
        assert!(!trust.allows_new());
        assert_eq!(trust.report.worst().unwrap().problem, Problem::OtherAccount);
        // Root is trusted.
        let root_owner = Fake {
            owner: Some(0),
            ..Fake::default()
        };
        assert!(check(&bin, &root_owner, MAX_WALK_ENTRIES).allows_new());
        // A program in a world-writable place is refused.
        let open = root.join("open/bin");
        let in_open = open.join("claude");
        write_file(&in_open, b"\x7fELF\x02\x01\x01\0", 0o755);
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let trust = check(&in_open, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!trust.allows_new());
        assert_eq!(trust.report.worst().unwrap().problem, Problem::Anyone);
        // A group with other members is grey (refused for a new find).
        let group_dir = tree();
        let group_root = std::fs::canonicalize(group_dir.path()).unwrap();
        let (_group_home, group_real, group_bin) = official(&group_root);
        std::fs::set_permissions(
            group_real.parent().unwrap(),
            std::fs::Permissions::from_mode(0o775),
        )
        .unwrap();
        let strict = Fake {
            group: Some(false),
            ..Fake::default()
        };
        let trust = check(&group_bin, &strict, MAX_WALK_ENTRIES);
        assert!(!trust.allows_new());
        assert_eq!(trust.report.worst().unwrap().problem, Problem::Group);
    }

    #[test]
    fn missing_binary_and_hostile_inputs_are_refused_without_running_them() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let missing = root.join("home/.local/bin/claude");
        let t = check(&missing, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        let worst = t.report.worst().unwrap();
        assert_eq!(worst.problem, Problem::Missing);
        assert_eq!(worst.role, Role::Program);
        assert!(t.report.refusal_lines()[0].starts_with("program_missing:"));
        assert!(t.hash.is_none());

        // A script that is not `env node` (a shell wrapper) is not followed
        // or run.
        let marker = root.join("marker");
        let shell = root.join("home/shell/bin/claude");
        write_file(
            &shell,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()).as_bytes(),
            0o755,
        );
        let t = check(&shell, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::CannotTell);
        assert_eq!(t.report.worst().unwrap().role, Role::Program);
        assert!(!marker.exists());

        // Text with no binary magic and no `#!`.
        let text = root.join("home/text/bin/claude");
        write_file(&text, b"not an executable\n", 0o755);
        assert!(!check(&text, &Fake::default(), MAX_WALK_ENTRIES).allows_new());

        // A non-executable native file.
        let noexec = root.join("home/noexec/bin/claude");
        write_file(&noexec, b"\x7fELF\x02\x01\x01\0", 0o644);
        assert!(!check(&noexec, &Fake::default(), MAX_WALK_ENTRIES).allows_new());

        // A directory instead of a program.
        let dir = root.join("home/dir/bin/claude");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!check(&dir, &Fake::default(), MAX_WALK_ENTRIES).allows_new());

        // A link loop.
        let a = root.join("home/loop/bin/claude");
        let b = root.join("home/loop/bin/claude2");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        std::os::unix::fs::symlink(&b, &a).unwrap();
        let t = check(&a, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::CannotTell);

        // A Node script whose package.json is not Claude Code's, or is not
        // JSON: which code it loads can't be told.
        let (_h, pkg, _s, _n, bin) = npm(&root.join("pkg"));
        write_file(&pkg.join("package.json"), b"{bad json", 0o644);
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::CannotTell);
        assert_eq!(t.report.worst().unwrap().role, Role::InstallFolder);

        // A Node script with no package.json.
        std::fs::remove_file(pkg.join("package.json")).unwrap();
        assert!(!check(&bin, &Fake::default(), MAX_WALK_ENTRIES).allows_new());
    }

    #[test]
    fn trust_and_the_version_rule_are_checked_in_the_right_order() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let (_home, _real, bin) = official(&root);
        let ok = claude::Candidate {
            program: &bin,
            version_ok: true,
        };
        let r = judge_claude_candidate(ok, &scratch, MAX_WALK_TIME);
        assert_eq!(r.verdict, CandidateVerdict::Allowed);
        assert!(r.trust.allows_new());
        // Trusted but below the minimum: the finder's version rule refuses.
        let old = claude::Candidate {
            program: &bin,
            version_ok: false,
        };
        let r = judge_claude_candidate(old, &scratch, MAX_WALK_TIME);
        assert_eq!(r.verdict, CandidateVerdict::VersionNotAccepted);
        // Trust refused: version is not considered, and nothing is run even
        // when the finder would have accepted the version.
        let marker = root.join("version-read-marker");
        let bad = root.join("bad/bin/claude");
        write_file(
            &bad,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()).as_bytes(),
            0o777,
        );
        for version_ok in [true, false] {
            let r = judge_claude_candidate(
                Candidate {
                    program: &bad,
                    version_ok,
                },
                &scratch,
                MAX_WALK_TIME,
            );
            assert_eq!(r.verdict, CandidateVerdict::TrustRefused, "{version_ok}");
            assert!(!marker.exists());
        }
    }
}

/// Codex program trust: shell-installer binaries under ~/.codex's program
/// folders, npm Node scripts with `@openai/codex`, ownership/permissions,
/// symlink escapes, hashing and the trust-before-version order. Nothing is
/// run and the rest of ~/.codex (settings, history, sign-in) is never read.
#[cfg(unix)]
mod codex_check {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use super::super::claude::{self, Candidate};
    use super::super::*;
    use super::Fake;

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn write_file(p: &Path, bytes: &[u8], mode: u32) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn link(target: &Path, at: &Path) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, at).unwrap();
    }

    /// npm's global layout for Codex: `bin/codex` -> `@openai/codex` Node
    /// script, with Node beside it and a dependency in the package tree.
    fn npm(dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let home = dir.join("home");
        let prefix = home.join(".npm-global");
        let pkg = prefix.join("lib/node_modules/@openai/codex");
        write_file(
            &pkg.join("package.json"),
            br#"{"name":"@openai/codex","version":"0.180.0"}"#,
            0o644,
        );
        let script = pkg.join("bin/codex.js");
        write_file(&script, b"#!/usr/bin/env node\n// codex\n", 0o755);
        write_file(
            &pkg.join("node_modules/dep/index.js"),
            b"module.exports=1;",
            0o644,
        );
        let node = prefix.join("bin/node");
        write_file(&node, b"#!/bin/sh\nexit 0\n", 0o755);
        let bin = prefix.join("bin/codex");
        link(
            Path::new("../lib/node_modules/@openai/codex/bin/codex.js"),
            &bin,
        );
        (home, pkg, script, node, bin)
    }

    fn check(bin: &Path, host: &Fake, max_entries: usize) -> AgentTrust {
        check_codex_limited(bin, host, max_entries, MAX_WALK_TIME)
    }

    #[test]
    fn shell_installer_program_folders_are_trusted_without_opening_the_rest() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let home = root.join("home");
        // Older shell-installer layout: ~/.codex/bin/codex.
        let legacy = home.join(".codex/bin/codex");
        write_file(&legacy, b"\x7fELF\x02\x01\x01\0codex binary", 0o755);
        // Planted settings, history and sign-in beside it: unreadable, and
        // never opened or walked by the trust check.
        for (rel, bytes) in [
            (".codex/auth.json", b"secret token".as_slice()),
            (".codex/config.toml", b"model = \"x\"".as_slice()),
            (".codex/sessions/old.jsonl", b"history".as_slice()),
        ] {
            write_file(&home.join(rel), bytes, 0o000);
        }
        let t = check(&legacy, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.kind, Kind::Codex);
        assert_eq!(t.shape, claude::Shape::NativeBinary);
        let h = t.hash.as_ref().expect("hash");
        assert_eq!(h.program, legacy);
        assert_eq!(h.sha256.len(), 64);
        // The current shell-installer layout:
        // ~/.codex/packages/standalone/current/bin/codex -> releases/<v>.
        let release = home.join(".codex/packages/standalone/releases/0.180.0");
        let real = release.join("bin/codex");
        write_file(&real, b"\x7fELF\x02\x01\x01\0codex binary", 0o755);
        std::fs::create_dir_all(home.join(".codex/packages/standalone")).unwrap();
        link(
            Path::new("releases/0.180.0"),
            &home.join(".codex/packages/standalone/current"),
        );
        let current = home.join(".codex/packages/standalone/current/bin/codex");
        let t = check(&current, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(
            t.hash.as_ref().unwrap().program,
            std::fs::canonicalize(&real).unwrap()
        );
        // The launcher link in ~/.local/bin is accepted too (its real
        // program is under ~/.codex/packages/standalone).
        let launcher = home.join(".local/bin/codex");
        link(&current, &launcher);
        let t = check(&launcher, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.kind, Kind::Codex);
    }

    #[test]
    fn symlinks_to_codex_settings_or_outside_are_refused() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let home = root.join("home");
        // A program path whose target is the owner's sign-in or config is
        // refused as can't tell, never trusted or hashed.
        let secret = home.join(".codex/auth.json");
        write_file(&secret, b"\x7fELF\x02\x01\x01\0not a program", 0o755);
        let via_bin = home.join(".codex/bin/codex");
        link(&secret, &via_bin);
        let t = check(&via_bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.findings[0].problem, Problem::CannotTell);
        assert_eq!(t.report.findings[0].role, Role::Program);
        assert!(t.hash.is_none());
        let config = home.join(".codex/config.toml");
        write_file(&config, b"\x7fELF\x02\x01\x01\0not a program", 0o755);
        let launcher = home.join(".local/bin/codex");
        link(&config, &launcher);
        assert!(!check(&launcher, &Fake::default(), MAX_WALK_ENTRIES).allows_new());

        // Anything else under ~/.codex is not a program path either.
        let sessions = home.join(".codex/sessions/run/codex");
        write_file(&sessions, b"\x7fELF\x02\x01\x01\0not a program", 0o755);
        assert!(!check(&sessions, &Fake::default(), MAX_WALK_ENTRIES).allows_new());

        // A link from a shell-installer path to an untrusted open folder is
        // refused for anyone able to change it.
        let outside = root.join("outside");
        let target = outside.join("codex");
        write_file(&target, b"\x7fELF\x02\x01\x01\0evil", 0o755);
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o777)).unwrap();
        let escape = home.join(".codex/bin/codex-escape");
        link(&target, &escape);
        // `check_codex_limited` is called directly on the escaped path: the
        // path is not in a program folder, so it is refused as can't tell.
        let t = check(&escape, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());

        // A foreign account's program is refused as other-account.
        let other = Fake {
            owner: Some(4242),
            ..Fake::default()
        };
        let good = home.join(".codex/bin/codex-good");
        write_file(&good, b"\x7fELF\x02\x01\x01\0codex", 0o755);
        let t = check(&good, &other, MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::OtherAccount);
    }

    #[test]
    fn npm_node_script_is_trusted_and_a_wrong_package_is_refused() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let (home, pkg, script, node, bin) = npm(&root);
        let marker = root.join("executed-marker");
        write_file(
            &node,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()).as_bytes(),
            0o755,
        );
        write_file(&home.join(".codex/auth.json"), b"secret", 0o000);
        write_file(&home.join(".codex/config.toml"), b"model = \"x\"", 0o000);
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.kind, Kind::Codex);
        assert_eq!(t.shape, claude::Shape::EnvNode);
        assert_eq!(t.node.as_deref(), Some(node.as_path()));
        assert_eq!(t.package.as_deref(), Some(pkg.as_path()));
        let h = t.hash.as_ref().expect("hash");
        assert_eq!(h.program, std::fs::canonicalize(&script).unwrap());
        assert!(h.node_sha256.as_ref().is_some_and(|s| s.len() == 64));
        assert!(!marker.exists(), "the trust check ran Node");
        // A dependency anyone can change is found by the package walk.
        write_file(
            &pkg.join("node_modules/dep/index.js"),
            b"module.exports=2;",
            0o666,
        );
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::Anyone);
        assert_eq!(t.report.worst().unwrap().role, Role::InstallFolder);
        // A Codex launcher pointing at Claude Code's package is not Codex.
        write_file(
            &pkg.join("node_modules/dep/index.js"),
            b"module.exports=1;",
            0o644,
        );
        write_file(
            &pkg.join("package.json"),
            br#"{"name":"@anthropic-ai/claude-code"}"#,
            0o644,
        );
        let t = check(&bin, &Fake::default(), MAX_WALK_ENTRIES);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::CannotTell);
        assert_eq!(t.report.worst().unwrap().role, Role::InstallFolder);
        // Too large a package tree is refused with its own reason.
        write_file(
            &pkg.join("package.json"),
            br#"{"name":"@openai/codex"}"#,
            0o644,
        );
        for i in 0..40 {
            write_file(&pkg.join(format!("lib/m{i}.js")), b"x", 0o644);
        }
        let t = check(&bin, &Fake::default(), 10);
        assert!(!t.allows_new());
        assert_eq!(t.report.worst().unwrap().problem, Problem::TooLarge);
        assert!(t.hash.is_none());
    }

    #[test]
    fn homebrew_link_and_hash_recheck_before_a_card() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let real = root.join("opt/homebrew/Cellar/codex/0.180.0/bin/codex");
        write_file(&real, b"\x7fELF\x02\x01\x01\0codex brew", 0o755);
        let bin = root.join("opt/homebrew/bin/codex");
        link(&real, &bin);
        let _closed = stand_in::set(&root, Arc::new(stand_in::Closed));
        let mut t = check_codex(&bin, &scratch, MAX_WALK_TIME);
        assert!(t.allows_new(), "{:?}", t.report.findings);
        assert_eq!(t.kind, Kind::Codex);
        let old_hash = t.hash.clone().unwrap();
        assert!(t.before_card(&scratch, MAX_WALK_TIME));
        assert_eq!(t.hash.as_ref(), Some(&old_hash));
        // Same bytes: no recheck. Changed bytes: rechecked with Codex rules.
        write_file(&real, b"\x7fELF\x02\x01\x01\0changed safely", 0o755);
        assert!(t.before_card(&scratch, MAX_WALK_TIME));
        let new_hash = t.hash.clone().unwrap();
        assert_ne!(new_hash.sha256, old_hash.sha256);
        // Changed to bytes anyone can change: refused before it serves.
        write_file(&real, b"\x7fELF\x02\x01\x01\0changed badly", 0o666);
        assert!(!t.before_card(&scratch, MAX_WALK_TIME));
        assert_eq!(t.report.worst().unwrap().problem, Problem::Anyone);
        assert!(t.hash.is_none());
        // Removed before the card: refused as missing.
        std::fs::remove_file(&real).unwrap();
        assert!(!t.before_card(&scratch, MAX_WALK_TIME));
        assert_eq!(t.report.worst().unwrap().problem, Problem::Missing);
    }

    #[test]
    fn codex_trust_and_version_are_checked_in_the_right_order_without_running() {
        let d = tree();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let (_home, _pkg, _script, _node, bin) = npm(&root);
        let r = judge_codex_candidate(
            Candidate {
                program: &bin,
                version_ok: true,
            },
            &scratch,
            MAX_WALK_TIME,
        );
        assert_eq!(r.verdict, CandidateVerdict::Allowed);
        assert!(r.trust.allows_new());
        assert_eq!(r.trust.kind, Kind::Codex);
        let r = judge_codex_candidate(
            Candidate {
                program: &bin,
                version_ok: false,
            },
            &scratch,
            MAX_WALK_TIME,
        );
        assert_eq!(r.verdict, CandidateVerdict::VersionNotAccepted);
        // Trust refused: version is not considered, nothing is run.
        let marker = root.join("version-read-marker");
        let bad = root.join("bad/codex");
        write_file(
            &bad,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()).as_bytes(),
            0o777,
        );
        for version_ok in [true, false] {
            let r = judge_codex_candidate(
                Candidate {
                    program: &bad,
                    version_ok,
                },
                &scratch,
                MAX_WALK_TIME,
            );
            assert_eq!(r.verdict, CandidateVerdict::TrustRefused, "{version_ok}");
            assert!(!marker.exists());
        }
    }
}
