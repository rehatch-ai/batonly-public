//! What a Claude Code or Codex program is, read from disk and never run.
//!
//! Both agents install as one of two shapes (measured from their official
//! installers, npm and Homebrew layouts):
//! - a native binary (Mach-O on macOS, ELF on Linux), including Codex's
//!   shell-installer program under `~/.codex/bin` or
//!   `~/.codex/packages/standalone`;
//! - a Node.js script whose first line is `#!/usr/bin/env node` (or
//!   `#!/usr/bin/env -S node`), linked from npm's global `bin` folder into
//!   its `@anthropic-ai/claude-code` (Claude Code) or `@openai/codex`
//!   (Codex) package folder.
//!
//! A native binary is checked as its real file and the folders above it.
//! A Node script is checked with the Node.js it runs on (looked up the way
//! the version read finds it: the program's own folder first, then the
//! system folders `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`,
//! `/bin`, `/usr/sbin`, `/sbin`) and its package folder, which is walked.
//! Anything else (a shell wrapper, a file with no recognised shape) can't
//! be told by reading and is refused.
//!
//! This module only reads. The program, Node.js and any script are never
//! started here; reading the version is a later step, only after the
//! trust check allows the program.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::Host;
use super::python::Found;

/// The npm package name the Claude Code launcher belongs to.
pub const PACKAGE_NAME: &str = "@anthropic-ai/claude-code";

/// The npm package name a Node-installed Codex launcher belongs to.
pub const CODEX_PACKAGE_NAME: &str = "@openai/codex";

/// The largest program or Node.js file hashed before it is refused as
/// unreadable to check.
const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;

/// The most bytes of a first line read to tell the program shape.
const MAX_FIRST_LINE: usize = 512;

/// The most bytes of a package's `package.json` read.
const MAX_PACKAGE_JSON: u64 = 4 * 1024 * 1024;

/// How tall a program file read in one go is.
const HASH_CHUNK: usize = 64 * 1024;

/// A candidate path handed to the trust check by the finder.
///
/// The finder (official installer, npm, Homebrew, `PATH`) supplies only
/// the program path. `version_ok` is the finder's version standing (at or
/// above its minimum), carried here so the two refusals are combined in
/// one place; the trust check itself never reads or runs the program. It
/// is shared by Claude Code and Codex candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate<'a> {
    /// The program as found (a link is kept; it is what will be run).
    pub program: &'a Path,
    /// Whether the version the finder read is accepted.
    pub version_ok: bool,
}

/// What a Claude Code program is, from its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A native executable (Mach-O, ELF or PE).
    NativeBinary,
    /// A `#!/usr/bin/env node` script.
    EnvNode,
    /// Anything else, including a shell wrapper or a file with no known
    /// executable shape.
    Other,
}

/// The SHA-256 of the program (and of its Node.js, for a Node script),
/// computed by reading the bytes, never by running it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramHash {
    /// The real program file hashed (every link followed).
    pub program: PathBuf,
    /// Lowercase hex SHA-256 of the program file's bytes.
    pub sha256: String,
    /// A Node script's real Node.js file (`None` for a native binary).
    pub node: Option<PathBuf>,
    /// The Node.js file's lowercase hex SHA-256.
    pub node_sha256: Option<String>,
}

/// Read what `bin` is, following links, without running it.
#[must_use]
pub fn shape(bin: &Path) -> Shape {
    use std::io::Read as _;
    let mut head = Vec::new();
    let Ok(f) = std::fs::File::open(bin) else {
        return Shape::Other;
    };
    if f.take(MAX_FIRST_LINE as u64)
        .read_to_end(&mut head)
        .is_err()
        || head.is_empty()
    {
        return Shape::Other;
    }
    if head.starts_with(b"#!") {
        if !head.contains(&b'\n') {
            return Shape::Other;
        }
        let first = head
            .split(|b| *b == b'\n')
            .next()
            .and_then(|l| std::str::from_utf8(l).ok())
            .unwrap_or_default();
        let words: Vec<&str> = first.split_ascii_whitespace().collect();
        return match words.as_slice() {
            ["#!/usr/bin/env", "node"] | ["#!/usr/bin/env", "-S", "node"] => Shape::EnvNode,
            _ => Shape::Other,
        };
    }
    if native_magic(&head) {
        Shape::NativeBinary
    } else {
        Shape::Other
    }
}

/// Whether the first bytes are a known native executable format: ELF,
/// Mach-O (thin or fat) or PE.
fn native_magic(head: &[u8]) -> bool {
    const MACHO: &[[u8; 4]] = &[
        [0xfe, 0xed, 0xfa, 0xce], // MH_MAGIC
        [0xce, 0xfa, 0xed, 0xfe], // MH_CIGAM
        [0xfe, 0xed, 0xfa, 0xcf], // MH_MAGIC_64
        [0xcf, 0xfa, 0xed, 0xfe], // MH_CIGAM_64
        [0xca, 0xfe, 0xba, 0xbe], // FAT_MAGIC
        [0xbe, 0xba, 0xfe, 0xca], // FAT_CIGAM
        [0xca, 0xfe, 0xba, 0xbf], // FAT_MAGIC_64
        [0xbf, 0xba, 0xfe, 0xca], // FAT_CIGAM_64
    ];
    head.starts_with(b"\x7fELF")
        || head.starts_with(b"MZ")
        || head
            .get(..4)
            .is_some_and(|m| MACHO.iter().any(|magic| m == magic))
}

/// A regular file with an execute bit (links followed).
#[must_use]
pub fn executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The folders a bare `env node` is looked up in for `program`, in order:
/// the program's own folder, then the system folders the version read's
/// PATH carries. No owner-only folder (their shell's PATH) is included.
#[must_use]
pub(super) fn node_dirs(program: &Path, host: &dyn Host) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut add = |d: PathBuf| {
        if !out.contains(&d) {
            out.push(d);
        }
    };
    if let Some(parent) = program.parent() {
        add(parent.to_path_buf());
    }
    for d in host.node_dirs() {
        add(d);
    }
    out
}

/// The first executable `node` in [`node_dirs`] for `program`.
#[must_use]
pub(super) fn node_on(program: &Path, host: &dyn Host) -> Option<PathBuf> {
    for dir in node_dirs(program, host) {
        for p in crate::runtime::program_files(&dir.join("node")) {
            if executable(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// The package folder of a Node script `script` (its real folder when
/// `package.json` there names [`PACKAGE_NAME`]). `Err` gives the path to
/// name in the finding when there is no such package: a missing, too
/// large or unreadable `package.json`, or another package's name.
///
/// # Errors
///
/// `Err(path)` when the script's package can't be identified by reading.
pub fn package_root(script: &Path) -> Result<PathBuf, PathBuf> {
    package_root_named(script, PACKAGE_NAME)
}

/// The package folder of a Node script `script` whose `package.json` names
/// `name`.
fn package_root_named(script: &Path, name: &str) -> Result<PathBuf, PathBuf> {
    let real = super::resolve_traced(script).map_err(|_| script.to_path_buf())?;
    let real = real.real;
    let Some(caller_folder) = real.parent() else {
        return Err(real);
    };
    // The launcher sits at the package root (`cli.js`) or in its `bin`
    // folder (`bin/codex.js`); check those two folders' manifests, never
    // higher.
    let candidates: Vec<&Path> = std::iter::once(caller_folder)
        .chain(
            (caller_folder.file_name().is_some_and(|n| n == "bin"))
                .then(|| caller_folder.parent())
                .flatten(),
        )
        .collect();
    for folder in &candidates {
        let manifest = folder.join("package.json");
        let Ok(m) = std::fs::metadata(&manifest) else {
            continue;
        };
        if !m.is_file() || m.len() > MAX_PACKAGE_JSON {
            continue;
        }
        let Ok(bytes) = std::fs::read(&manifest) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if v.get("name").and_then(serde_json::Value::as_str) == Some(name) {
            return Ok((*folder).to_path_buf());
        }
    }
    Err(caller_folder.to_path_buf())
}

/// What the check reads for `bin` of `shape`.
pub(super) fn discover(bin: &Path, shape: Shape, host: &dyn Host) -> Found {
    discover_named(bin, shape, host, PACKAGE_NAME)
}

/// Like [`discover`], for Codex (`@openai/codex`). A native binary from the
/// shell installer under `~/.codex` is accepted only in its `bin` or
/// `packages/standalone` program folders; the rest of `~/.codex` (settings,
/// history, sign-in) is never opened or walked.
pub(super) fn discover_codex(bin: &Path, shape: Shape, host: &dyn Host) -> Found {
    let mut found = Found::default();
    let Ok(traced) = super::resolve_traced(bin) else {
        return found;
    };
    if !crate::runtime::acp::find::codex_program_path_allowed(bin)
        || !crate::runtime::acp::find::codex_program_path_allowed(&traced.real)
    {
        found.cannot_tell_program.push(bin.to_path_buf());
        return found;
    }
    discover_named(bin, shape, host, CODEX_PACKAGE_NAME)
}

fn discover_named(bin: &Path, shape: Shape, host: &dyn Host, package: &str) -> Found {
    let mut found = Found::default();
    // A missing program or an unfollowable link is reported by the walk of
    // the program itself, with its own reason; don't add a second one.
    let Ok(traced) = super::resolve_traced(bin) else {
        return found;
    };
    let real = traced.real;
    if !executable(bin) {
        found.cannot_tell_program.push(bin.to_path_buf());
    }
    match shape {
        Shape::NativeBinary => {}
        Shape::EnvNode => {
            found.entry_limit_is_too_large = true;
            if let Some(node) = node_on(bin, host) {
                found.interpreter = Some(node);
            } else {
                found.cannot_tell.push(bin.to_path_buf());
            }
            match package_root_named(&real, package) {
                Ok(root) => found.install_dirs.push(root),
                Err(path) => found.cannot_tell_installs.push(path),
            }
        }
        Shape::Other => found.cannot_tell_program.push(bin.to_path_buf()),
    }
    found
}

/// Hash the program `bin` (its real file) and, for a Node script, the
/// Node.js it runs on, by reading only. `found` is from [`discover`] for
/// the same path. A missing, non-regular or over-large file, or a read
/// that passes `max_time`, is an error: never a guessed hash.
pub(super) fn hash_for(
    bin: &Path,
    found: &Found,
    max_time: Duration,
) -> Result<ProgramHash, String> {
    let real = super::resolve_traced(bin)
        .map_err(|e| format!("{}: {e}", bin.display()))?
        .real;
    let sha256 = hash_file(&real, max_time)?;
    let (node, node_sha256) = match &found.interpreter {
        Some(n) => {
            let nr = super::resolve_traced(n)
                .map_err(|e| format!("{}: {e}", n.display()))?
                .real;
            let sha = hash_file(&nr, max_time)?;
            (Some(nr), Some(sha))
        }
        None => (None, None),
    };
    Ok(ProgramHash {
        program: real,
        sha256,
        node,
        node_sha256,
    })
}

fn hash_file(path: &Path, max_time: Duration) -> Result<String, String> {
    use std::fmt::Write as _;
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if meta.len() > MAX_HASH_BYTES {
        return Err(format!("{}: too large to hash", path.display()));
    }
    let started = Instant::now();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    let mut total = 0u64;
    loop {
        if started.elapsed() > max_time {
            return Err(format!("{}: hashing took too long", path.display()));
        }
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_HASH_BYTES {
            return Err(format!("{}: too large to hash", path.display()));
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn file(p: &Path, bytes: &[u8], mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, bytes).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn shapes_are_read_from_the_first_bytes() {
        let d = tempfile::tempdir().unwrap();
        let p = |name: &str, bytes: &[u8]| {
            let f = d.path().join(name);
            file(&f, bytes, 0o755);
            shape(&f)
        };
        assert_eq!(
            p("native", b"\x7fELF\x02\x01\x01\0rest"),
            Shape::NativeBinary
        );
        assert_eq!(p("macho", b"\xcf\xfa\xed\xfe\0\0"), Shape::NativeBinary);
        assert_eq!(p("pe", b"MZ\x90\0"), Shape::NativeBinary);
        assert_eq!(p("node", b"#!/usr/bin/env node\n"), Shape::EnvNode);
        assert_eq!(p("nodeS", b"#!/usr/bin/env -S node\n"), Shape::EnvNode);
        let others: [(&str, &[u8]); 5] = [
            ("shell", b"#!/bin/sh\nexec x\n"),
            ("other-node", b"#!/usr/bin/env -S node --no-warnings\n"),
            ("text", b"not a binary\n"),
            ("empty", b""),
            ("node-no-newline", b"#!/usr/bin/env node"),
        ];
        for (name, bytes) in others {
            assert_eq!(p(name, bytes), Shape::Other, "{name}");
        }
        assert_eq!(shape(&d.path().join("missing")), Shape::Other);
    }

    #[test]
    fn a_node_script_keeps_its_package_and_resolves_node() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        let pkg = root.join("lib/node_modules/@anthropic-ai/claude-code");
        file(
            &pkg.join("package.json"),
            br#"{"name":"@anthropic-ai/claude-code"}"#,
            0o644,
        );
        let script = pkg.join("cli.js");
        file(&script, b"#!/usr/bin/env node\n", 0o755);
        let bin = root.join("bin");
        file(&bin.join("node"), b"#!/bin/sh\n", 0o755);
        let link = bin.join("claude");
        std::os::unix::fs::symlink(&script, &link).unwrap();
        assert_eq!(package_root(&link), Ok(pkg.clone()));
        assert_eq!(shape(&link), Shape::EnvNode);
        // Another package's manifest, or none, can't be told.
        file(&pkg.join("package.json"), br#"{"name":"other"}"#, 0o644);
        assert!(package_root(&link).is_err());
        std::fs::remove_file(pkg.join("package.json")).unwrap();
        assert!(package_root(&link).is_err());
    }
}
