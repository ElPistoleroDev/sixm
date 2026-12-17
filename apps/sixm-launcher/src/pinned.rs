//! A release named by a server operator, in place of the latest signed one.
//!
//! With `sixm-pin.json` beside `sixm-launcher.exe`, every start asks the
//! operator's pin URL which release tag to use (plain text, such as
//! `test-61`), downloads that release's `sixm.dll` and `SHA256SUMS.txt` from
//! `github.com/<repo>/releases/download/<tag>/`, and installs the DLL only when
//! its SHA-256 is the one the list gives. Anything that goes wrong leaves the
//! `sixm.dll` already in the mods folder as it is, and the game still starts.
//!
//! The list comes from the same release as the DLL, so it shows the file
//! arrived whole, not who made it. The signed official update (`update` in
//! main.rs) is untouched; this path runs only when an operator's file asks
//! for it, and then that update is skipped.

use crate::{DLL_LIMIT, atomic, read, say};
use larp_net::update::sha256_hex;
use serde::Deserialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The file beside `sixm-launcher.exe` that turns this on.
pub const FILE: &str = "sixm-pin.json";
/// Where releases come from when the file names no `repo`.
pub const DEFAULT_REPO: &str = "ElPistoleroDev/sixm";
const DLL: &str = "sixm.dll";
const SUMS: &str = "SHA256SUMS.txt";
const TAG_LIMIT: u64 = 256;
const SUMS_LIMIT: u64 = 64 * 1024;

/// `sixm-pin.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// An `https://` address that answers with a release tag as plain text.
    pin_url: Option<String>,
    /// `owner/name` of the GitHub repository whose releases are used.
    repo: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Pin {
    pub url: String,
    pub repo: String,
}

/// The pin beside the launcher: `None` without the file or with an empty
/// `pin_url` (the official signed release is used, as ever). A file that is
/// there but wrong is an error, so a typo doesn't quietly fall back.
pub fn load(dir: &Path) -> Result<Option<Pin>, String> {
    let file = dir.join(FILE);
    let bytes = match read(&file, SUMS_LIMIT) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{FILE}: {e}")),
    };
    parse(&bytes).map_err(|e| format!("{FILE}: {e}"))
}

fn parse(bytes: &[u8]) -> Result<Option<Pin>, String> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let f: File = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let Some(url) = f
        .pin_url
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
    else {
        return Ok(None);
    };
    if !url.starts_with("https://") || url.chars().any(char::is_whitespace) {
        return Err("pin_url must be a single https:// address".into());
    }
    let repo = f
        .repo
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_owned());
    if !valid_repo(&repo) {
        return Err(format!("repo must be owner/name, not {repo:?}"));
    }
    Ok(Some(Pin { url, repo }))
}

fn valid_part(s: &str, most: usize) -> bool {
    (1..=most).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        // Not `.` or `..`: the part goes into a URL path.
        && !s.bytes().all(|b| b == b'.')
}

/// A release tag that is safe in a URL path: `[A-Za-z0-9._-]{1,64}`, and not
/// only dots.
pub fn valid_tag(tag: &str) -> bool {
    valid_part(tag, 64)
}

fn valid_repo(repo: &str) -> bool {
    repo.split_once('/')
        .is_some_and(|(owner, name)| valid_part(owner, 100) && valid_part(name, 100))
}

/// The tag in the pin URL's answer: one line, surrounding space ignored.
pub fn parse_tag(bytes: &[u8]) -> Result<String, String> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| "the pin is not text".to_owned())?;
    let tag = text.trim();
    if valid_tag(tag) {
        Ok(tag.to_owned())
    } else {
        Err("the pin is not a release tag (letters, digits, '.', '_' or '-', up to 64)".into())
    }
}

/// `file`'s SHA-256 in a `SHA256SUMS.txt` (`<hex> *name` or `<hex>  name`
/// lines), in lower case. `None` when it isn't listed, or is listed twice
/// with different hashes.
pub fn parse_sums(bytes: &[u8], file: &str) -> Option<String> {
    let text = if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        // Windows PowerShell writes UTF-16 unless told otherwise.
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16(&units).ok()?
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        String::from_utf8(bytes.to_vec()).ok()?
    };
    let mut found: Option<String> = None;
    for line in text.lines() {
        let Some((hash, name)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name).trim_end();
        if !name.eq_ignore_ascii_case(file) {
            continue;
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let hash = hash.to_ascii_lowercase();
        match &found {
            Some(seen) if *seen != hash => return None,
            _ => found = Some(hash),
        }
    }
    found
}

/// `github.com/<repo>/releases/download/<tag>/<file>`: never the API, which
/// is rate-limited.
pub fn release_url(repo: &str, tag: &str, file: &str) -> String {
    format!("https://github.com/{repo}/releases/download/{tag}/{file}")
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The pinned build was downloaded, checked and put in place.
    Installed(String),
    /// `sixm.dll` already is the pinned build.
    Current(String),
    /// Something failed; the `sixm.dll` that was there is left as it is.
    Kept(String),
}

/// Puts the pinned release's `sixm.dll` in `mods`. `fetch(url, most)` gets
/// at most `most` bytes. Never fails: a problem is an [`Outcome::Kept`].
pub fn install(
    pin: &Pin,
    mods: &Path,
    fetch: impl Fn(&str, u64) -> Result<Vec<u8>, String>,
    game_is_running: impl Fn() -> Result<bool, String>,
) -> Outcome {
    match try_install(pin, mods, fetch, game_is_running) {
        Ok(o) => o,
        Err(e) => Outcome::Kept(e),
    }
}

fn try_install(
    pin: &Pin,
    mods: &Path,
    fetch: impl Fn(&str, u64) -> Result<Vec<u8>, String>,
    game_is_running: impl Fn() -> Result<bool, String>,
) -> Result<Outcome, String> {
    let tag = parse_tag(&fetch(&pin.url, TAG_LIMIT).map_err(|e| format!("pin URL: {e}"))?)?;
    let sums = fetch(&release_url(&pin.repo, &tag, SUMS), SUMS_LIMIT)
        .map_err(|e| format!("{SUMS} of {tag}: {e}"))?;
    let want = parse_sums(&sums, DLL)
        .ok_or_else(|| format!("{SUMS} of {tag} has no single hash for {DLL}"))?;
    fs::create_dir_all(mods).map_err(|e| format!("{}: {e}", mods.display()))?;
    let _lock = lock(mods)?;
    let target = mods.join(DLL);
    let old = match read(&target, DLL_LIMIT) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read the existing {DLL}: {e}")),
    };
    if old.as_deref().map(sha256_hex).as_ref() == Some(&want) {
        return Ok(Outcome::Current(tag));
    }
    let dll = fetch(&release_url(&pin.repo, &tag, DLL), DLL_LIMIT)
        .map_err(|e| format!("{DLL} of {tag}: {e}"))?;
    let got = sha256_hex(&dll);
    if got != want {
        return Err(format!(
            "{DLL} of {tag} does not match {SUMS} (got {got}, listed {want})"
        ));
    }
    if !dll.starts_with(b"MZ") {
        return Err(format!("{DLL} of {tag} is not a Windows DLL"));
    }
    if game_is_running()? {
        return Err("the game started during the download".into());
    }
    if let Some(bytes) = old {
        atomic(&mods.join("sixm.dll.before-launcher.bak"), &bytes)
            .map_err(|e| format!("could not back up {DLL}: {e}"))?;
    }
    // Written beside it, then renamed over it: never half a DLL.
    atomic(&target, &dll).map_err(|e| format!("could not install {DLL}: {e}"))?;
    Ok(Outcome::Installed(tag))
}

/// The same lock as the official update takes, so two launchers don't write
/// the DLL at once.
fn lock(mods: &Path) -> Result<fs::File, String> {
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    let mut open = fs::OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    open.share_mode(0);
    open.open(mods.join(".sixm-launcher.lock"))
        .map_err(|e| format!("could not lock the mods folder: {e}"))
}

/// A GET over HTTPS of at most `most` bytes. Redirects are followed (GitHub
/// sends release files on to its download host).
pub fn fetch(url: &str, most: u64) -> Result<Vec<u8>, String> {
    use std::time::Duration;
    let wait = Some(Duration::from_secs(30));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        .timeout_global(None)
        .timeout_connect(wait)
        .timeout_recv_response(wait)
        // Silence ends it, not a slow line: the DLL is tens of megabytes.
        .timeout_per_read(wait)
        .build()
        .into();
    let mut res = agent
        .get(url)
        .header("Cache-Control", "no-cache")
        .call()
        .map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    res.body_mut()
        .with_config()
        .limit(most)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

/// Installs the pin, telling the player what happened. Returns whether a pin
/// file is there (and so the official update must be skipped). A file that
/// can't be used is said, and the DLL in place is kept: the operator chose
/// not to follow the official release, so that isn't put in instead.
pub fn run(
    launcher_dir: Option<PathBuf>,
    mods: &Path,
    game_is_running: impl Fn() -> Result<bool, String>,
) -> bool {
    let pin = match launcher_dir.as_deref().map(load).transpose() {
        Ok(Some(Some(pin))) => pin,
        Ok(_) => return false,
        Err(e) => {
            say!("{e}. Starting with the sixm.dll already in the mods folder.");
            return true;
        }
    };
    say!("Checking the release pinned by {FILE} ({})...", pin.repo);
    match install(&pin, mods, fetch, game_is_running) {
        Outcome::Installed(tag) => {
            say!("SixM from release {tag} verified against {SUMS} and installed.")
        }
        Outcome::Current(tag) => say!("SixM from release {tag} is already installed."),
        Outcome::Kept(why) => say!(
            "Pinned release not installed ({why}). Starting with the sixm.dll already in the mods folder."
        ),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SAMPLE: &[u8] = b"MZ pinned build";

    fn pin() -> Pin {
        Pin {
            url: "https://example.org/live.txt".into(),
            repo: "owner/sixm".into(),
        }
    }
    fn sums_for(bytes: &[u8]) -> Vec<u8> {
        format!(
            "{} *sixm.dll\r\n{} *sixm_host.dll\r\n",
            sha256_hex(bytes).to_uppercase(),
            sha256_hex(b"host")
        )
        .into_bytes()
    }
    /// A fake network: URL → answer. Records what was asked for.
    fn net<'a>(
        answers: &'a [(&'a str, Result<Vec<u8>, String>)],
        asked: &'a RefCell<Vec<String>>,
    ) -> impl Fn(&str, u64) -> Result<Vec<u8>, String> + 'a {
        move |url, _| {
            asked.borrow_mut().push(url.to_owned());
            answers
                .iter()
                .find(|(u, _)| *u == url)
                .map_or_else(|| Err("HTTP 404".into()), |(_, a)| a.clone())
        }
    }
    const TAG_URL: &str = "https://example.org/live.txt";
    const SUMS_URL: &str = "https://github.com/owner/sixm/releases/download/test-61/SHA256SUMS.txt";
    const DLL_URL: &str = "https://github.com/owner/sixm/releases/download/test-61/sixm.dll";

    #[test]
    fn tags() {
        for good in ["test-61", "p11.197", "v1_2", "a", &"x".repeat(64)] {
            assert!(valid_tag(good), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "../x",
            "a b",
            "a?b",
            "a%2fb",
            "tag\n",
            "ü",
            &"x".repeat(65),
        ] {
            assert!(!valid_tag(bad), "{bad:?}");
        }
        assert_eq!(parse_tag(b"\xef\xbb\xbftest-61\r\n").unwrap(), "test-61");
        assert!(parse_tag(b"test-61\nother").is_err());
        assert!(parse_tag(b"<html>").is_err());
        assert!(parse_tag(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn sums() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!("{a} *sixm_host.dll\r\n{b} *sixm.dll\r\n");
        assert_eq!(
            parse_sums(text.as_bytes(), "sixm.dll"),
            Some("b".repeat(64))
        );
        assert_eq!(
            parse_sums(format!("{b}  sixm.dll\n").as_bytes(), "sixm.dll"),
            Some("b".repeat(64))
        );
        // UTF-16 with a byte-order mark, as Windows PowerShell writes it.
        let mut wide = vec![0xff, 0xfe];
        wide.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(parse_sums(&wide, "sixm.dll"), Some("b".repeat(64)));
        assert_eq!(
            parse_sums(format!("{a} *sixm.dll.bak\n").as_bytes(), "sixm.dll"),
            None
        );
        assert_eq!(parse_sums(b"", "sixm.dll"), None);
        assert_eq!(parse_sums(b"abc *sixm.dll\n", "sixm.dll"), None);
        // Two different hashes for one file: trust neither.
        let twice = format!("{a} *sixm.dll\n{b} *sixm.dll\n");
        assert_eq!(parse_sums(twice.as_bytes(), "sixm.dll"), None);
    }

    #[test]
    fn config() {
        assert_eq!(parse(b"{}").unwrap(), None);
        assert_eq!(parse(br#"{"pin_url":"  "}"#).unwrap(), None);
        assert_eq!(
            parse(br#"{"pin_url":"https://example.org/live.txt"}"#).unwrap(),
            Some(Pin {
                url: "https://example.org/live.txt".into(),
                repo: DEFAULT_REPO.into()
            })
        );
        assert_eq!(
            parse(b"\xef\xbb\xbf{\"pin_url\":\"https://example.org/l\",\"repo\":\"o/r\"}")
                .unwrap()
                .unwrap()
                .repo,
            "o/r"
        );
        for bad in [
            br#"{"pin_url":"http://example.org/live.txt"}"#.as_slice(),
            br#"{"pin_url":"https://example.org/a b"}"#,
            br#"{"pin_url":"https://example.org/l","repo":"o"}"#,
            br#"{"pin_url":"https://example.org/l","repo":"o/../x"}"#,
            br#"{"pin_url":"https://example.org/l","repo":"../r"}"#,
            br#"{"pin_url":"https://example.org/l","pin":"typo"}"#,
            b"not json",
        ] {
            assert!(parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        let t = tempfile::tempdir().unwrap();
        assert_eq!(load(t.path()).unwrap(), None);
    }

    #[test]
    fn installs_the_pinned_build_when_it_matches() {
        let t = tempfile::tempdir().unwrap();
        let mods = t.path().join("mods");
        fs::create_dir(&mods).unwrap();
        fs::write(mods.join("sixm.dll"), b"MZ official").unwrap();
        let answers = [
            (TAG_URL, Ok(b"test-61\n".to_vec())),
            (SUMS_URL, Ok(sums_for(SAMPLE))),
            (DLL_URL, Ok(SAMPLE.to_vec())),
        ];
        let asked = RefCell::new(Vec::new());
        let got = install(&pin(), &mods, net(&answers, &asked), || Ok(false));
        assert_eq!(got, Outcome::Installed("test-61".into()));
        assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), SAMPLE);
        assert_eq!(
            fs::read(mods.join("sixm.dll.before-launcher.bak")).unwrap(),
            b"MZ official"
        );
        assert!(asked.borrow().iter().all(|u| !u.contains("api.github.com")));
        // Next start: the DLL is not downloaded again.
        asked.borrow_mut().clear();
        let again = install(&pin(), &mods, net(&answers, &asked), || {
            panic!("nothing to install")
        });
        assert_eq!(again, Outcome::Current("test-61".into()));
        assert!(!asked.borrow().iter().any(|u| u == DLL_URL));
    }

    #[test]
    fn any_failure_keeps_the_dll_that_was_there() {
        let wrong = [
            // Hash mismatch.
            vec![
                (TAG_URL, Ok(b"test-61".to_vec())),
                (SUMS_URL, Ok(sums_for(b"MZ something else"))),
                (DLL_URL, Ok(SAMPLE.to_vec())),
            ],
            // A tag that would leave the release folder.
            vec![(TAG_URL, Ok(b"../../x".to_vec()))],
            // The pin URL is down.
            vec![(TAG_URL, Err("connection refused".into()))],
            // No SHA256SUMS.txt.
            vec![
                (TAG_URL, Ok(b"test-61".to_vec())),
                (DLL_URL, Ok(SAMPLE.to_vec())),
            ],
            // No sixm.dll in the release.
            vec![
                (TAG_URL, Ok(b"test-61".to_vec())),
                (SUMS_URL, Ok(sums_for(SAMPLE))),
            ],
            // Listed, but not a DLL.
            vec![
                (TAG_URL, Ok(b"test-61".to_vec())),
                (SUMS_URL, Ok(sums_for(b"text"))),
                (DLL_URL, Ok(b"text".to_vec())),
            ],
        ];
        for answers in &wrong {
            let t = tempfile::tempdir().unwrap();
            let mods = t.path().join("mods");
            fs::create_dir(&mods).unwrap();
            fs::write(mods.join("sixm.dll"), b"MZ official").unwrap();
            let asked = RefCell::new(Vec::new());
            let got = install(&pin(), &mods, net(answers, &asked), || Ok(false));
            assert!(matches!(got, Outcome::Kept(_)), "{got:?}");
            assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), b"MZ official");
            // Nothing half-written is left beside it.
            let names: Vec<_> = fs::read_dir(&mods)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| n != ".sixm-launcher.lock")
                .collect();
            assert_eq!(names, ["sixm.dll"], "{got:?}");
        }
    }

    #[test]
    fn a_game_started_meanwhile_keeps_the_dll() {
        let t = tempfile::tempdir().unwrap();
        let mods = t.path().join("mods");
        fs::create_dir(&mods).unwrap();
        fs::write(mods.join("sixm.dll"), b"MZ official").unwrap();
        let answers = [
            (TAG_URL, Ok(b"test-61".to_vec())),
            (SUMS_URL, Ok(sums_for(SAMPLE))),
            (DLL_URL, Ok(SAMPLE.to_vec())),
        ];
        let asked = RefCell::new(Vec::new());
        let got = install(&pin(), &mods, net(&answers, &asked), || Ok(true));
        assert!(matches!(got, Outcome::Kept(_)));
        assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), b"MZ official");
    }

    #[test]
    fn without_the_file_nothing_is_pinned() {
        let t = tempfile::tempdir().unwrap();
        let mods = t.path().join("mods");
        // No sixm-pin.json: the official update runs, as before.
        assert!(!run(Some(t.path().to_owned()), &mods, || panic!(
            "no install"
        )));
        assert!(!run(None, &mods, || panic!("no install")));
        // An empty pin_url is the same as no file.
        fs::write(t.path().join(FILE), b"{\"pin_url\":\"\"}").unwrap();
        assert!(!run(Some(t.path().to_owned()), &mods, || panic!(
            "no install"
        )));
        assert!(!mods.exists());
        // A broken file still skips the official update: the DLL in place is kept.
        fs::write(t.path().join(FILE), b"{\"pin_url\":\"http://x\"}").unwrap();
        assert!(run(Some(t.path().to_owned()), &mods, || panic!(
            "no install"
        )));
        assert!(!mods.exists());
    }
}
