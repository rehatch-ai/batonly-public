//! "Send feedback" (#404): `feedback_preview` and `feedback_send`.
//!
//! The app uploads nothing itself. The report is a short text the user
//! wrote plus four facts about the build, put into the address of GitHub's
//! new-issue form and opened in the user's browser. That GET hands the
//! report to github.com (and to its sign-in page for a signed-out user) as
//! soon as the page opens, and the address stays in the browser history;
//! the issue is posted only when the user presses Submit. Problems cross as a code plus
//! parameters ([`IpcError`]); the sentences are the web view's
//! (`src/lib/feedback.ts`).
//!
//! What a report holds, and nothing else: the user's text, the app version,
//! the update channel, the operating system and the CPU architecture. No
//! device or peer names, no paths, no login name, no keys, no log lines, no
//! task content. A home folder path the user typed is replaced by `~`, and
//! text that looks like it holds a key, a token or a pairing link is
//! refused ([`holds_secret`], read with hidden characters removed). The
//! sheet shows the exact body that [`feedback_send`] builds (both call
//! [`draft`]), and `feedback_send` opens only a previewed body (`token`).
//! There is no logs option: log export waits on #286.
//!
//! The page can't name the address: it is the constant below, opened by a
//! command whose only argument is the text.

use std::fmt::Write as _;

use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

use crate::billing::IpcError;
use crate::updates::Channel;

/// Most characters of the user's text.
pub const TEXT_MAX_CHARS: usize = 2000;

/// GitHub's bug-report form for the project. The title, version and report
/// are added as query parameters (`what-happened` is the form's first box;
/// the form ignores `body`). Public if the repository is public: the sheet
/// says so. (The address is the one place to change if feedback goes elsewhere.)
const ISSUE_FORM: &str =
    "https://github.com/rehatch-ai/batonly-public/issues/new?template=bug_report.yml";

/// A fixed title: the user's text goes in the body only.
const TITLE: &str = "Beta feedback";

/// The longest address handed to the browser; GitHub refuses much more.
const URL_MAX: usize = 7000;

/// Prefixes of keys and tokens, matched anywhere in the folded text: text
/// holding one is refused, so a pasted secret doesn't travel to a form.
/// (`sk-or-` covers `sk-or-v1-`.)
const KEY_PREFIXES: [&str; 11] = [
    "sk-or-",
    "sk-ant-",
    "sk-proj-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
];

/// Parts of a pairing link, on any host (the app's link is
/// `https://batonly.ai/pair#...`, the app scheme is `batonly://pair#...`).
/// (`pair%23` is the same with the `#` encoded.)
const LINK_PARTS: [&str; 3] = ["batonly://", "pair#", "pair%23"];

/// Shortest base64 run beginning `eyJ` (the start of a JSON object) taken as
/// a pairing payload or a token on its own. The run may follow other
/// letters or digits in the same word (`xeyJ...`, `pair%2523eyJ...`,
/// `pair\u0023eyJ...`: a link encoded twice leaves the payload glued to
/// the `2523` or `u0023`).
const PAYLOAD_RUN_MIN: usize = 16;

/// Shortest token after `Bearer`.
const BEARER_MIN: usize = 16;

/// Shortest run of hexadecimal digits taken as a key or hash.
const HEX_RUN_MIN: usize = 64;

/// Fewest lowercase words joined by hyphens taken as a pairing phrase.
const PHRASE_WORDS_MIN: usize = 6;

/// The facts about this build that a report carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Facts {
    pub version: &'static str,
    pub channel: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
}

impl Facts {
    /// This build's facts, from compile-time constants only.
    #[must_use]
    pub fn this_build() -> Self {
        Self {
            version: batonly_core::VERSION,
            channel: Channel::BUILT.as_str(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
        }
    }
}

/// What the sheet shows before anything opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    /// The body exactly as the form will hold it.
    pub body: String,
    /// Where it goes: `github_issue`.
    pub destination: &'static str,
    /// SHA-256 of `body`, hex: `feedback_send` opens only the report
    /// previewed with it. Not a secret: a page can always ask for a
    /// preview itself, so this keeps the sheet honest, not a hostile page.
    pub token: String,
}

/// The report and the address that opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub body: String,
    pub url: String,
}

/// Characters that show nothing or change how text reads: zero-width and
/// joiner characters, bidirectional controls, the soft hyphen, filler
/// characters, variation selectors, Unicode tags, and control characters
/// other than a line break or a tab.
fn hidden_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}')
        || (c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
}

/// A zero-width joiner or an emoji/text selector right after a symbol that
/// is not ASCII (an emoji: `❤️`, `👩‍💻`): allowed, as emoji pickers type
/// them. After a letter, a digit or ASCII it is hidden text.
fn emoji_part(prev: Option<char>, c: char) -> bool {
    matches!(c, '\u{200D}' | '\u{FE0E}' | '\u{FE0F}')
        && prev.is_some_and(|p| !p.is_ascii() && !p.is_alphanumeric())
}

/// Whether `text` holds a hidden character that isn't part of an emoji.
fn holds_hidden(text: &str) -> bool {
    let mut prev = None;
    for c in text.chars() {
        if hidden_char(c) && !emoji_part(prev, c) {
            return true;
        }
        prev = Some(c);
    }
    false
}

/// `text` as the secret checks read it: every hidden character removed
/// (also those an emoji may use), letter forms folded (full-width letters
/// and the like), every dash a hyphen, lowercase.
fn folded(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    text.chars()
        .nfkc()
        .filter(|c| !hidden_char(*c))
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}' => '-',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Maximal runs of letters, digits, `-`, `_` and `.` in `s`.
fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .filter(|t| !t.is_empty())
}

/// Whether `text` looks like it holds a key, a token or a pairing link.
/// Reads the folded text, so hidden characters, dash look-alikes and
/// capitals don't hide one. A match is refused whatever else is around it.
fn holds_secret(text: &str) -> bool {
    let f = folded(text);
    if KEY_PREFIXES.iter().any(|m| f.contains(m)) || LINK_PARTS.iter().any(|m| f.contains(m)) {
        return true;
    }
    // `Bearer <token>` (also with a colon, `=` or extra spaces).
    let mut rest = f.as_str();
    while let Some(i) = rest.find("bearer") {
        rest = &rest[i + "bearer".len()..];
        let after = rest.trim_start_matches([' ', '\t', ':', '=', '\n', '\r']);
        if tokens(after).next().is_some_and(|t| {
            after.starts_with(t) && t.len() >= BEARER_MIN && t.bytes().any(|b| b.is_ascii_digit())
        }) {
            return true;
        }
    }
    tokens(&f).any(|t| {
        // Split at dots too: `abc.<64 hex>` is still a hex run.
        let hex = t
            .split(['.', '-', '_'])
            .any(|p| p.len() >= HEX_RUN_MIN && p.bytes().all(|b| b.is_ascii_hexdigit()));
        // A bare pairing payload: base64url of `{"` starts `eyJ`. It need not
        // start the word: a double-encoded link leaves it after `2523` or
        // `u0023`, and a stray letter in front must not hide it.
        let payload = t.split('.').any(|p| {
            p.match_indices("eyj")
                .any(|(i, _)| p.len() - i >= PAYLOAD_RUN_MIN)
        });
        hex || payload || is_phrase(t)
    })
}

/// Six or more lowercase words joined by `-`, `_` or `.` (a pass phrase or
/// a word code). Words with spaces between them are ordinary text, and
/// are not refused.
fn is_phrase(token: &str) -> bool {
    let words: Vec<&str> = token.split(['-', '_', '.']).collect();
    words.len() >= PHRASE_WORDS_MIN
        && words
            .iter()
            .all(|w| (2..=12).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_lowercase()))
}

/// `text` with the home folder `home` written as `~`. Letter case and the
/// two separators don't matter. A Windows home also matches with the
/// `\\?\` or `\\.\` prefix (`\\?\UNC\` for a network home), and in its 8.3
/// short form (`C:\Users\LONGNA~1`). A match must end at a separator or a
/// character that can't be part of a folder name's word.
fn scrub_home(text: &str, home: Option<&str>) -> String {
    let key = |c: char| {
        if c == '\\' {
            '/'
        } else {
            c.to_ascii_lowercase()
        }
    };
    let Some(home) = home.map(str::trim) else {
        return text.to_owned();
    };
    let mut h: String = home.chars().map(key).collect();
    if let Some(rest) = h.strip_prefix("//?/unc/") {
        h = format!("//{rest}");
    } else if let Some(rest) = h.strip_prefix("//?/").or_else(|| h.strip_prefix("//./")) {
        h = rest.to_owned();
    }
    let h = h.trim_end_matches('/');
    // Not the root, nor a bare drive (`C:`).
    if h.chars().count() < 2 || !h.contains('/') {
        return text.to_owned();
    }
    let mut forms = vec![h.to_owned()];
    let windows = h.starts_with("//") || h.as_bytes().get(1) == Some(&b':');
    if windows {
        if let Some((parent, name)) = h.rsplit_once('/') {
            let stem: String = name
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(6)
                .collect();
            if (name.chars().count() > 8 || name.contains([' ', '.'])) && !stem.is_empty() {
                forms.push(format!("{parent}/{stem}~1"));
            }
        }
        for f in forms.clone() {
            if let Some(r) = f.strip_prefix("//") {
                forms.push(format!("//?/unc/{r}"));
            } else {
                forms.push(format!("//?/{f}"));
                forms.push(format!("//./{f}"));
            }
        }
    }
    // Longest first, so a prefixed form wins over the plain one inside it.
    forms.sort_by_key(|f| std::cmp::Reverse(f.chars().count()));
    let forms: Vec<Vec<char>> = forms.iter().map(|f| f.chars().collect()).collect();
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    'scan: while i < chars.len() {
        for form in &forms {
            let end = i + form.len();
            if end <= chars.len()
                && chars[i..end]
                    .iter()
                    .map(|c| key(*c))
                    .eq(form.iter().copied())
                && chars
                    .get(end)
                    .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '~')))
            {
                out.push('~');
                i = end;
                continue 'scan;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Everything except unreserved characters, as `%XX`.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Builds the report, or says why it can't be sent. Codes:
/// `feedback_empty`, `feedback_too_long` (`max`), `feedback_has_secret`,
/// `feedback_hidden_text`.
pub fn draft(facts: &Facts, text: &str, home: Option<&str>) -> Result<Draft, IpcError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(IpcError::new("feedback_empty"));
    }
    if text.chars().count() > TEXT_MAX_CHARS {
        return Err(IpcError::new("feedback_too_long").with("max", TEXT_MAX_CHARS));
    }
    // The secret check reads the text with hidden characters taken out, so
    // `sk<zero-width space>-or-v1-...` is still a key.
    if holds_secret(text) {
        return Err(IpcError::new("feedback_has_secret"));
    }
    if holds_hidden(text) {
        return Err(IpcError::new("feedback_hidden_text"));
    }
    let text = scrub_home(text, home);
    let body = format!(
        "{text}\n\n---\nBatonly {} ({})\n{} {}\n",
        facts.version, facts.channel, facts.os, facts.arch
    );
    let url = format!(
        "{ISSUE_FORM}&title={}&batonly-version={}&what-happened={}",
        percent_encode(TITLE),
        percent_encode(facts.version),
        percent_encode(&body)
    );
    if url.len() > URL_MAX {
        return Err(IpcError::new("feedback_too_long").with("max", TEXT_MAX_CHARS));
    }
    Ok(Draft { body, url })
}

/// The preview token of `body`: SHA-256, hex.
fn token_of(body: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(body.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// This user's home folder: `USERPROFILE` first on Windows, `HOME` first elsewhere.
fn home_dir() -> Option<String> {
    let order = if cfg!(windows) {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    order
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|h| !h.is_empty()))
}

/// The sheet's preview of `text`.
fn preview_of(text: &str, home: Option<&str>) -> Result<Preview, IpcError> {
    let d = draft(&Facts::this_build(), text, home)?;
    Ok(Preview {
        token: token_of(&d.body),
        body: d.body,
        destination: "github_issue",
    })
}

/// Opens the draft's address with `open`, and nothing else; only when the
/// draft is the one previewed as `token` (else `feedback_preview_changed`,
/// nothing opens).
fn send_with<E>(
    text: &str,
    token: &str,
    home: Option<&str>,
    open: impl FnOnce(&str) -> Result<(), E>,
) -> Result<(), IpcError> {
    let d = draft(&Facts::this_build(), text, home)?;
    if token_of(&d.body) != token {
        return Err(IpcError::new("feedback_preview_changed"));
    }
    open(&d.url).map_err(|_| IpcError::new("open_failed").with("url", ISSUE_FORM))
}

/// What the report would hold: nothing opens, nothing is sent.
#[tauri::command]
pub async fn feedback_preview(text: String) -> Result<Preview, IpcError> {
    preview_of(&text, home_dir().as_deref())
}

/// Opens GitHub's new-issue form in the browser, with the report filled in,
/// if it is still the report previewed as `token`.
#[tauri::command]
pub async fn feedback_send(app: AppHandle, text: String, token: String) -> Result<(), IpcError> {
    send_with(&text, &token, home_dir().as_deref(), |url| {
        app.opener().open_url(url, None::<&str>)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use batonly_core::pairing as payload;

    const HOME: &str = "/Users/canary-login";
    const HEX64: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn facts() -> Facts {
        Facts {
            version: "1.2.3",
            channel: "beta",
            os: "macos",
            arch: "aarch64",
        }
    }

    fn code(e: &IpcError) -> String {
        serde_json::to_value(e).unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn refused(text: &str) -> String {
        code(&draft(&facts(), text, None).unwrap_err())
    }

    fn ch(u: u32) -> char {
        char::from_u32(u).unwrap()
    }

    #[test]
    fn a_report_is_the_text_and_four_facts() {
        let d = draft(&facts(), "  The inbox is slow.  ", Some(HOME)).unwrap();
        assert_eq!(
            d.body,
            "The inbox is slow.\n\n---\nBatonly 1.2.3 (beta)\nmacos aarch64\n"
        );
        assert!(d.url.starts_with(
            "https://github.com/rehatch-ai/batonly-public/issues/new?template=bug_report.yml&title=Beta%20feedback&batonly-version=1.2.3&what-happened="
        ));
        assert!(!d.url.contains(' ') && !d.url.contains('\n'));
    }

    #[test]
    fn the_preview_is_the_body_that_opens() {
        // Both commands build through `draft`: the body of one is in the address of the other.
        let d = draft(&facts(), "a & b = c?", None).unwrap();
        assert!(d.url.ends_with(&percent_encode(&d.body)));
        assert!(d.url.contains("a%20%26%20b%20%3D%20c%3F"));
    }

    #[test]
    fn this_builds_facts_hold_no_login_name_path_or_key() {
        let f = serde_json::to_string(&Facts::this_build()).unwrap();
        let d = draft(&Facts::this_build(), "hello", None).unwrap();
        let mut canaries = vec![
            "canary-login".to_owned(),
            "/Users".to_owned(),
            "sk-or".to_owned(),
        ];
        canaries.extend(
            [
                "HOME",
                "USERPROFILE",
                "USER",
                "USERNAME",
                "LOGNAME",
                "HOSTNAME",
            ]
            .iter()
            .filter_map(|var| std::env::var(var).ok())
            .filter(|v| v.len() > 2),
        );
        for c in &canaries {
            assert!(!f.contains(c.as_str()), "facts hold {c}");
            assert!(!d.body.contains(c.as_str()), "report holds {c}");
        }
        // Exactly these four fields.
        let v: serde_json::Value = serde_json::from_str(&f).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["arch", "channel", "os", "version"]);
    }

    #[test]
    fn a_unix_home_folder_in_the_text_becomes_a_tilde() {
        let d = draft(
            &facts(),
            "It crashed at /Users/canary-login/Documents/x.txt and /users/CANARY-LOGIN/y",
            Some(HOME),
        )
        .unwrap();
        assert!(
            d.body
                .starts_with("It crashed at ~/Documents/x.txt and ~/y")
        );
        assert!(!d.url.to_lowercase().contains("canary-login"));
        // A longer name that starts the same is someone else's folder.
        let other = scrub_home("/Users/canary-login2/a", Some(HOME));
        assert_eq!(other, "/Users/canary-login2/a");
        assert_eq!(scrub_home("x /Users/canary-login", Some(HOME)), "x ~");
    }

    #[test]
    fn a_windows_home_matches_in_any_case_and_either_separator() {
        let home = Some(r"C:\Users\Canary Login");
        let t = r"a c:\users\canary login\x b C:/USERS/CANARY LOGIN/y c \\?\C:\Users\Canary Login\z d C:\Users\CANARY~1\w";
        let s = scrub_home(t, home);
        assert_eq!(s, r"a ~\x b ~/y c ~\z d ~\w");
        // A trailing separator on the variable changes nothing.
        assert_eq!(
            scrub_home(r"C:\Users\Canary Login\q", Some(r"C:\Users\Canary Login\")),
            r"~\q"
        );
    }

    #[test]
    fn a_network_home_matches_with_and_without_the_long_prefix() {
        let home = Some(r"\\FileServer\Homes\canary");
        let s = scrub_home(
            r"one \\fileserver\homes\CANARY\a two \\?\UNC\FileServer\Homes\canary\b three //FILESERVER/homes/canary",
            home,
        );
        assert_eq!(s, r"one ~\a two ~\b three ~");
        // The variable itself in its long form.
        assert_eq!(
            scrub_home(
                r"\\fileserver\homes\canary\c",
                Some(r"\\?\UNC\FileServer\Homes\canary")
            ),
            r"~\c"
        );
    }

    #[test]
    fn a_root_or_bare_drive_home_changes_nothing() {
        for h in ["/", "C:\\", "C:", " "] {
            assert_eq!(
                scrub_home(r"path /x/y C:\z", Some(h)),
                r"path /x/y C:\z",
                "{h}"
            );
        }
        assert_eq!(scrub_home("path /x/y", None), "path /x/y");
    }

    #[test]
    fn key_and_token_shapes_are_refused() {
        for t in [
            "my key sk-or-v1-abcdef",
            "SK-OR-V1-ABC",
            "sk-ant-api03-xyz",
            "use sk-proj-abc123",
            "token ghp_abcdefghijklmnop",
            "github_pat_11ABCDEFG",
            "gho_abc",
            "xoxb-123-456",
            "Authorization: Bearer abcdefghij0123456789",
            "bearer=abcdefghij0123456789xyz",
            HEX64,
            &format!("hash {}", HEX64.to_uppercase()),
            &format!("file.{HEX64}.bin"),
        ] {
            assert_eq!(refused(t), "feedback_has_secret", "{t}");
        }
        // Not keys: one bearer without a token, short hex, a sentence.
        for t in [
            "the bearer of bad news",
            "commit 0123456789abcdef",
            "it failed after six or seven tries and then went quiet",
            "my email",
            // `eyj` inside ordinary words, and runs too short to be a payload.
            "honeyjar and monkeyjoke",
            "pair%2523eyJ2Ijox",
            // The edge: 15 characters from `eyj` on is not enough.
            "pair%2523eyJ2IjoxLCJyIjo",
        ] {
            assert!(draft(&facts(), t, None).is_ok(), "{t}");
        }
    }

    #[test]
    fn pairing_links_are_refused_on_any_host_and_in_any_case() {
        for t in [
            "link https://batonly.ai/pair#eyJ2IjoxfQ",
            "HTTPS://BATONLY.AI/PAIR#abc",
            "staging https://staging.example/pair#abc",
            "https://evil.example/pair#abc",
            "batonly://pair#eyJ2IjoxfQ",
            "BATONLY://PAIR#x",
            // The app also takes this form, which has no `pair#` in it.
            "batonly://pair/#eyJ2IjoxfQ",
            "batonly.ai/pair%23abc",
            // The bare fragment: base64url of a JSON object.
            "it was eyJ2IjoxLCJyIjoid3NzOi8v",
            // The same payload behind a double-encoded `#` (#914 B), or with
            // a letter in front.
            "pair%2523eyJ2IjoxLCJyIjoid3NzOi8v",
            "pair\\u0023eyJ2IjoxLCJyIjoid3NzOi8v",
            "xeyJ2IjoxLCJyIjoid3NzOi8v",
            // The edge: 16 characters from `eyj` on is enough.
            "pair%2523eyJ2IjoxLCJyIjoi",
            "https://batonly.ai/pair%252523eyJ2IjoxLCJyIjoid3NzOi8v",
            // A six-word code joined by hyphens.
            "code apple-river-stone-cloud-tiger-maple",
            "apple.river.stone.cloud.tiger.maple",
        ] {
            assert_eq!(refused(t), "feedback_has_secret", "{t}");
        }
        assert_eq!(refused(payload::LINK_PREFIX), "feedback_has_secret");
        assert_eq!(refused(payload::LINK_PREFIX_APP), "feedback_has_secret");
        // Five words is not a code, nor are six with spaces.
        assert!(draft(&facts(), "apple-river-stone-cloud-tiger", None).is_ok());
        assert!(draft(&facts(), "apple river stone cloud tiger maple", None).is_ok());
    }

    #[test]
    fn hidden_characters_do_not_hide_a_secret() {
        // Each is taken out before the key and link checks, and the text
        // is still refused as a secret.
        for u in [
            0x200B, 0x200C, 0x200D, 0x200E, 0x200F, 0x2060, 0x2061, 0x2062, 0x2063, 0x2064, 0xFEFF,
            0x202A, 0x202B, 0x202C, 0x202D, 0x202E, 0x2066, 0x2067, 0x2068, 0x2069, 0x00AD,
            0xE0041, 0xFE0F, 0xE0100,
        ] {
            let c = ch(u);
            for t in [
                format!("sk{c}-or-v1-abc"),
                format!("https://batonly.ai/pa{c}ir#x"),
                format!("gh{c}p_abc"),
            ] {
                assert_eq!(refused(&t), "feedback_has_secret", "U+{u:04X} in {t:?}");
            }
        }
        // Full-width letters and a dash look-alike.
        assert_eq!(refused("ｓｋ\u{2010}or\u{2011}v1"), "feedback_has_secret");
    }

    #[test]
    fn hidden_characters_are_refused_on_their_own() {
        for u in [
            0x200B, 0x200C, 0x200D, 0x200E, 0x200F, 0x2060, 0x2061, 0x2062, 0x2063, 0x2064, 0xFEFF,
            0x202A, 0x202B, 0x202C, 0x202D, 0x202E, 0x2066, 0x2067, 0x2068, 0x2069, 0x00AD,
            0xE0001, 0xE0041, 0xE007F, 0xFE00, 0xFE0E, 0xFE0F, 0xE0100, 0x180E, 0x3164, 0x0007,
            0x001B, 0x007F,
        ] {
            let t = format!("hi{}there", ch(u));
            assert_eq!(refused(&t), "feedback_hidden_text", "U+{u:04X}");
        }
        assert!(draft(&facts(), "two\nlines\tand tab\r\nend", None).is_ok());
    }

    #[test]
    fn emoji_joiners_and_selectors_after_an_emoji_are_allowed() {
        for t in [
            "love it \u{2764}\u{FE0F}",
            "dev \u{1F469}\u{200D}\u{1F4BB} here",
        ] {
            assert!(draft(&facts(), t, None).is_ok(), "{t:?}");
        }
        // After an ASCII letter or a CJK letter they are hidden text.
        assert_eq!(refused("a\u{FE0F}b"), "feedback_hidden_text");
        assert_eq!(refused("\u{6F22}\u{200D}x"), "feedback_hidden_text");
    }

    #[test]
    fn empty_and_long_text_are_refused() {
        assert_eq!(refused(" \n "), "feedback_empty");
        let long = "a ".repeat(TEXT_MAX_CHARS);
        let e = draft(&facts(), &long, None).unwrap_err();
        assert_eq!(code(&e), "feedback_too_long");
        assert_eq!(
            serde_json::to_value(&e).unwrap()["params"]["max"],
            TEXT_MAX_CHARS
        );
        assert!(draft(&facts(), &"ab ".repeat(TEXT_MAX_CHARS / 3), None).is_ok());
    }

    #[test]
    fn text_that_encodes_past_the_address_limit_is_refused() {
        // 2000 three-byte characters encode to 18000 bytes.
        let wide = "\u{20AC} ".repeat(TEXT_MAX_CHARS / 2);
        assert_eq!(refused(&wide), "feedback_too_long");
    }

    fn opened_with(text: &str, token: &str) -> (Result<(), IpcError>, Vec<String>) {
        let mut opened = Vec::new();
        let r = send_with(text, token, None, |url| {
            opened.push(url.to_owned());
            Ok::<(), ()>(())
        });
        (r, opened)
    }

    #[test]
    fn send_opens_only_the_previewed_report_on_the_issue_form() {
        let p = preview_of("hello", None).unwrap();
        assert_eq!(p.token.len(), 64);
        let (r, opened) = opened_with("hello", &p.token);
        assert!(r.is_ok());
        assert_eq!(opened.len(), 1);
        assert!(opened[0].starts_with(ISSUE_FORM));
        assert!(opened[0].ends_with(&percent_encode(&p.body)));
        // Another text, or no preview: nothing opens.
        let (r, opened) = opened_with("hello, more", &p.token);
        assert_eq!(code(&r.unwrap_err()), "feedback_preview_changed");
        assert_eq!(opened, Vec::<String>::new());
        let (r, opened) = opened_with("hello", "");
        assert_eq!(code(&r.unwrap_err()), "feedback_preview_changed");
        assert_eq!(opened, Vec::<String>::new());
        // A refused text opens nothing.
        let (r, opened) = opened_with("sk-or-v1-x", &p.token);
        assert_eq!(code(&r.unwrap_err()), "feedback_has_secret");
        assert_eq!(opened, Vec::<String>::new());
    }

    #[test]
    fn a_failure_to_open_names_the_form() {
        let p = preview_of("hello", None).unwrap();
        let e = send_with("hello", &p.token, None, |_| Err(())).unwrap_err();
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["code"], "open_failed");
        assert_eq!(v["params"]["url"], ISSUE_FORM);
    }
}
