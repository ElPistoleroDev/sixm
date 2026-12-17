//! A release named by a server operator, in place of the latest signed one.
//!
//! With `sixm-pin.json` beside `sixm-launcher.exe`, every start asks the
//! operator's pin URL which release tag to use (plain text, such as
//! `test-61`), downloads that release's `SHA256SUMS.txt`, `sixm.dll` and, when
//! the list names one, `sixm_host.dll` from
//! `github.com/<repo>/releases/download/<tag>/`, and installs them only when
//! each SHA-256 is the one the list gives. The two DLLs are a pair: anything
//! that goes wrong leaves both files already there as they are, and the game
//! still starts.
//!
//! The list comes from the same release as the DLLs, so it shows the files
//! arrived whole, not who made them. The signed official update (`update` in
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
const HOST: &str = "sixm_host.dll";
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
/// lines), in lower case; `None` when the list doesn't name it. A line for it
/// that isn't a hash, or two lines with different hashes, is an error.
pub fn listed(bytes: &[u8], file: &str) -> Result<Option<String>, String> {
    let text = if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        // Windows PowerShell writes UTF-16 unless told otherwise.
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16(&units).map_err(|_| format!("{SUMS} is not text"))?
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        String::from_utf8(bytes.to_vec()).map_err(|_| format!("{SUMS} is not text"))?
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
            return Err(format!("{SUMS} has no proper hash for {file}"));
        }
        let hash = hash.to_ascii_lowercase();
        match &found {
            Some(seen) if *seen != hash => {
                return Err(format!("{SUMS} lists {file} twice, with different hashes"));
            }
            _ => found = Some(hash),
        }
    }
    Ok(found)
}

/// `github.com/<repo>/releases/download/<tag>/<file>`: never the API, which
/// is rate-limited.
pub fn release_url(repo: &str, tag: &str, file: &str) -> String {
    format!("https://github.com/{repo}/releases/download/{tag}/{file}")
}

/// The release a pin named.
#[derive(Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    /// It has its own `sixm_host.dll`, which is now in place: the launcher's
    /// embedded host must not go over it.
    pub host: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The pinned files were downloaded, checked and put in place.
    Installed(Release),
    /// They already were in place.
    Current(Release),
    /// Something failed; `sixm.dll` and `sixm_host.dll` are left as they were.
    Kept(String),
}

/// Puts the pinned release's `sixm.dll` in `mods`, and its `sixm_host.dll`
/// (if it has one) in `host_dir`. `fetch(url, most)` gets at most `most`
/// bytes. Never fails: a problem is an [`Outcome::Kept`].
pub fn install(
    pin: &Pin,
    mods: &Path,
    host_dir: &Path,
    fetch: impl Fn(&str, u64) -> Result<Vec<u8>, String>,
    game_is_running: impl Fn() -> Result<bool, String>,
) -> Outcome {
    match try_install(pin, mods, host_dir, fetch, game_is_running) {
        Ok(o) => o,
        Err(e) => Outcome::Kept(e),
    }
}

/// One file of the release, where it goes, and what is there now.
struct Part {
    name: &'static str,
    dest: PathBuf,
    want: String,
    old: Option<Vec<u8>>,
    new: Vec<u8>,
}

fn try_install(
    pin: &Pin,
    mods: &Path,
    host_dir: &Path,
    fetch: impl Fn(&str, u64) -> Result<Vec<u8>, String>,
    game_is_running: impl Fn() -> Result<bool, String>,
) -> Result<Outcome, String> {
    let tag = parse_tag(&fetch(&pin.url, TAG_LIMIT).map_err(|e| format!("pin URL: {e}"))?)?;
    let sums = fetch(&release_url(&pin.repo, &tag, SUMS), SUMS_LIMIT)
        .map_err(|e| format!("{SUMS} of {tag}: {e}"))?;
    let dll = listed(&sums, DLL)
        .map_err(|e| format!("{e} ({tag})"))?
        .ok_or_else(|| format!("{SUMS} of {tag} lists no {DLL}"))?;
    let host = listed(&sums, HOST).map_err(|e| format!("{e} ({tag})"))?;
    let release = Release {
        tag,
        host: host.is_some(),
    };
    let mut wanted = vec![(DLL, mods, dll)];
    if let Some(hash) = host {
        wanted.push((HOST, host_dir, hash));
    }
    let mut locks = Vec::new();
    let mut parts = Vec::new();
    for (name, dir, want) in wanted {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if !locks.iter().any(|(d, _)| *d == dir) {
            locks.push((dir, lock(dir)?));
        }
        let dest = dir.join(name);
        let old = match read(&dest, DLL_LIMIT) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("cannot read the existing {name}: {e}")),
        };
        if old.as_deref().map(sha256_hex).as_ref() != Some(&want) {
            parts.push(Part {
                name,
                dest,
                want,
                old,
                new: Vec::new(),
            });
        }
    }
    if parts.is_empty() {
        return Ok(Outcome::Current(release));
    }
    let tag = &release.tag;
    // Every file is downloaded and checked before any is written.
    for part in &mut parts {
        let name = part.name;
        let bytes = fetch(&release_url(&pin.repo, tag, name), DLL_LIMIT)
            .map_err(|e| format!("{name} of {tag}: {e}"))?;
        let got = sha256_hex(&bytes);
        if got != part.want {
            return Err(format!(
                "{name} of {tag} does not match {SUMS} (got {got}, listed {})",
                part.want
            ));
        }
        if !bytes.starts_with(b"MZ") {
            return Err(format!("{name} of {tag} is not a Windows DLL"));
        }
        part.new = bytes;
    }
    if game_is_running()? {
        return Err("the game started during the download".into());
    }
    for (i, part) in parts.iter().enumerate() {
        if let Err(e) = put(part) {
            // Don't leave a new client with an old host, or the other way.
            for done in &parts[..i] {
                let _ = match &done.old {
                    Some(old) => atomic(&done.dest, old),
                    None => fs::remove_file(&done.dest),
                };
            }
            return Err(e);
        }
    }
    Ok(Outcome::Installed(release))
}

/// Backs up what is there, then writes beside it and renames it over it:
/// never half a DLL.
fn put(part: &Part) -> Result<(), String> {
    let name = part.name;
    if let Some(old) = &part.old {
        atomic(&part.dest.with_extension("dll.before-launcher.bak"), old)
            .map_err(|e| format!("could not back up {name}: {e}"))?;
    }
    atomic(&part.dest, &part.new).map_err(|e| format!("could not install {name}: {e}"))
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

/// What the launcher does after [`run`].
#[derive(Debug, PartialEq)]
pub enum Pinned {
    /// No pin: the official update and the embedded host, as ever.
    Off,
    /// The pinned release's own host is in place: leave it.
    OwnHost,
    /// The pinned release has no host: the embedded one goes in.
    EmbeddedHost,
    /// The pin failed: both files stay. The embedded host goes in only where
    /// there is none at all, so the game can start.
    Kept,
}

/// Installs the pin, telling the player what happened. Without a pin file the
/// official update runs as before. A file that can't be used is said, and the
/// DLLs in place are kept: the operator chose not to follow the official
/// release, so that isn't put in instead.
pub fn run(
    launcher_dir: Option<PathBuf>,
    mods: &Path,
    host_dir: &Path,
    game_is_running: impl Fn() -> Result<bool, String>,
) -> Pinned {
    let pin = match launcher_dir.as_deref().map(load).transpose() {
        Ok(Some(Some(pin))) => pin,
        Ok(_) => return Pinned::Off,
        Err(e) => {
            say!("{e}. Starting with the SixM files already in the mods folder.");
            return Pinned::Kept;
        }
    };
    say!("Checking the release pinned by {FILE} ({})...", pin.repo);
    let (release, done) = match install(&pin, mods, host_dir, fetch, game_is_running) {
        Outcome::Installed(r) => (r, "verified against SHA256SUMS.txt and installed"),
        Outcome::Current(r) => (r, "already installed"),
        Outcome::Kept(why) => {
            say!(
                "Pinned release not installed ({why}). Starting with the SixM files already in the mods folder."
            );
            return Pinned::Kept;
        }
    };
    let tag = &release.tag;
    if release.host {
        say!("SixM and its host from release {tag}: {done}.");
        Pinned::OwnHost
    } else {
        say!("SixM from release {tag}: {done}. The release has no host: using the launcher's.");
        Pinned::EmbeddedHost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const SAMPLE: &[u8] = b"MZ pinned build";
    const HOST_SAMPLE: &[u8] = b"MZ pinned host";

    fn pin() -> Pin {
        Pin {
            url: "https://example.org/live.txt".into(),
            repo: "owner/sixm".into(),
        }
    }
    /// A `SHA256SUMS.txt` as the test-build workflow writes it.
    fn sums_for(dll: &[u8], host: Option<&[u8]>) -> Vec<u8> {
        let mut text = format!("{} *sixm.dll\r\n", sha256_hex(dll).to_uppercase());
        if let Some(host) = host {
            text += &format!("{} *sixm_host.dll\r\n", sha256_hex(host).to_uppercase());
        }
        text.into_bytes()
    }
    type Answers<'a> = [(&'a str, Result<Vec<u8>, String>)];
    /// A fake network: URL → answer. Records what was asked for.
    fn net<'a>(
        answers: &'a Answers<'a>,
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
    const HOST_URL: &str = "https://github.com/owner/sixm/releases/download/test-61/sixm_host.dll";

    /// A mods folder with the official client and host in it.
    fn folder() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let mods = t.path().join("mods");
        fs::create_dir(&mods).unwrap();
        fs::write(mods.join("sixm.dll"), b"MZ official").unwrap();
        fs::write(mods.join("sixm_host.dll"), b"MZ official host").unwrap();
        (t, mods)
    }
    fn unchanged(mods: &Path) {
        assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), b"MZ official");
        assert_eq!(
            fs::read(mods.join("sixm_host.dll")).unwrap(),
            b"MZ official host"
        );
        // Nothing half-written or backed up is left beside them.
        let mut names: Vec<_> = fs::read_dir(mods)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n != ".sixm-launcher.lock")
            .collect();
        names.sort();
        assert_eq!(names, ["sixm.dll", "sixm_host.dll"]);
    }
    fn tag(host: bool) -> Release {
        Release {
            tag: "test-61".into(),
            host,
        }
    }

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
        let text =
            format!("{a} *sixm_host.dll\r\n{b} *sixm.dll\r\n{a} *SixM-Windows-Launcher.zip\r\n");
        assert_eq!(
            listed(text.as_bytes(), "sixm.dll"),
            Ok(Some("b".repeat(64)))
        );
        assert_eq!(
            listed(text.as_bytes(), "sixm_host.dll"),
            Ok(Some(a.clone()))
        );
        assert_eq!(
            listed(format!("{b}  sixm.dll\n").as_bytes(), "sixm.dll"),
            Ok(Some("b".repeat(64)))
        );
        // UTF-16 with a byte-order mark, as Windows PowerShell writes it.
        let mut wide = vec![0xff, 0xfe];
        wide.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(listed(&wide, "sixm.dll"), Ok(Some("b".repeat(64))));
        // Not named: none.
        assert_eq!(
            listed(format!("{a} *sixm.dll.bak\n").as_bytes(), "sixm.dll"),
            Ok(None)
        );
        assert_eq!(listed(b"", "sixm.dll"), Ok(None));
        assert_eq!(listed(text.as_bytes(), "other.dll"), Ok(None));
        // Named, but not usable: an error.
        assert!(listed(b"abc *sixm.dll\n", "sixm.dll").is_err());
        let twice = format!("{a} *sixm.dll\n{b} *sixm.dll\n");
        assert!(listed(twice.as_bytes(), "sixm.dll").is_err());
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
    fn installs_client_and_host_of_the_release() {
        let (_t, mods) = folder();
        let answers = [
            (TAG_URL, Ok(b"test-61\n".to_vec())),
            (SUMS_URL, Ok(sums_for(SAMPLE, Some(HOST_SAMPLE)))),
            (DLL_URL, Ok(SAMPLE.to_vec())),
            (HOST_URL, Ok(HOST_SAMPLE.to_vec())),
        ];
        let asked = RefCell::new(Vec::new());
        let got = install(&pin(), &mods, &mods, net(&answers, &asked), || Ok(false));
        assert_eq!(got, Outcome::Installed(tag(true)));
        assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), SAMPLE);
        assert_eq!(fs::read(mods.join("sixm_host.dll")).unwrap(), HOST_SAMPLE);
        assert_eq!(
            fs::read(mods.join("sixm.dll.before-launcher.bak")).unwrap(),
            b"MZ official"
        );
        assert_eq!(
            fs::read(mods.join("sixm_host.dll.before-launcher.bak")).unwrap(),
            b"MZ official host"
        );
        assert!(asked.borrow().iter().all(|u| !u.contains("api.github.com")));
        // Next start: nothing is downloaded again.
        asked.borrow_mut().clear();
        let again = install(&pin(), &mods, &mods, net(&answers, &asked), || {
            panic!("nothing to install")
        });
        assert_eq!(again, Outcome::Current(tag(true)));
        assert_eq!(*asked.borrow(), [TAG_URL, SUMS_URL]);
    }

    #[test]
    fn the_host_goes_to_the_host_folder() {
        let (t, mods) = folder();
        let host_dir = t.path().join("runner mods");
        let answers = [
            (TAG_URL, Ok(b"test-61".to_vec())),
            (SUMS_URL, Ok(sums_for(SAMPLE, Some(HOST_SAMPLE)))),
            (DLL_URL, Ok(SAMPLE.to_vec())),
            (HOST_URL, Ok(HOST_SAMPLE.to_vec())),
        ];
        let asked = RefCell::new(Vec::new());
        let got = install(&pin(), &mods, &host_dir, net(&answers, &asked), || {
            Ok(false)
        });
        assert_eq!(got, Outcome::Installed(tag(true)));
        assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), SAMPLE);
        assert_eq!(
            fs::read(host_dir.join("sixm_host.dll")).unwrap(),
            HOST_SAMPLE
        );
        assert_eq!(
            fs::read(mods.join("sixm_host.dll")).unwrap(),
            b"MZ official host"
        );
    }

    #[test]
    fn a_release_without_a_host_leaves_the_host_to_the_launcher() {
        let (_t, mods) = folder();
        let answers = [
            (TAG_URL, Ok(b"test-61".to_vec())),
            (SUMS_URL, Ok(sums_for(SAMPLE, None))),
            (DLL_URL, Ok(SAMPLE.to_vec())),
        ];
        let asked = RefCell::new(Vec::new());
        let got = install(&pin(), &mods, &mods, net(&answers, &asked), || Ok(false));
        assert_eq!(got, Outcome::Installed(tag(false)));
        assert_eq!(fs::read(mods.join("sixm.dll")).unwrap(), SAMPLE);
        assert_eq!(
            fs::read(mods.join("sixm_host.dll")).unwrap(),
            b"MZ official host"
        );
        assert!(!asked.borrow().iter().any(|u| u == HOST_URL));
    }

    #[test]
    fn any_failure_keeps_both_files() {
        let tag_ok = || (TAG_URL, Ok(b"test-61".to_vec()));
        let wrong: Vec<Vec<(&str, Result<Vec<u8>, String>)>> = vec![
            // The client doesn't match its hash.
            vec![
                tag_ok(),
                (
                    SUMS_URL,
                    Ok(sums_for(b"MZ something else", Some(HOST_SAMPLE))),
                ),
                (DLL_URL, Ok(SAMPLE.to_vec())),
                (HOST_URL, Ok(HOST_SAMPLE.to_vec())),
            ],
            // The host doesn't match its hash: the good client isn't put in either.
            vec![
                tag_ok(),
                (SUMS_URL, Ok(sums_for(SAMPLE, Some(b"MZ another host")))),
                (DLL_URL, Ok(SAMPLE.to_vec())),
                (HOST_URL, Ok(HOST_SAMPLE.to_vec())),
            ],
            // The host is listed but missing from the release.
            vec![
                tag_ok(),
                (SUMS_URL, Ok(sums_for(SAMPLE, Some(HOST_SAMPLE)))),
                (DLL_URL, Ok(SAMPLE.to_vec())),
            ],
            // A host line that isn't a hash.
            vec![
                tag_ok(),
                (
                    SUMS_URL,
                    Ok([sums_for(SAMPLE, None), b"xyz *sixm_host.dll\n".to_vec()].concat()),
                ),
                (DLL_URL, Ok(SAMPLE.to_vec())),
            ],
            // A tag that would leave the release folder.
            vec![(TAG_URL, Ok(b"../../x".to_vec()))],
            // The pin URL is down.
            vec![(TAG_URL, Err("connection refused".into()))],
            // No SHA256SUMS.txt.
            vec![tag_ok(), (DLL_URL, Ok(SAMPLE.to_vec()))],
            // No sixm.dll in the list.
            vec![
                tag_ok(),
                (
                    SUMS_URL,
                    Ok(format!("{} *sixm_host.dll\n", sha256_hex(HOST_SAMPLE)).into_bytes()),
                ),
            ],
            // No sixm.dll in the release.
            vec![tag_ok(), (SUMS_URL, Ok(sums_for(SAMPLE, None)))],
            // Listed, but not a DLL.
            vec![
                tag_ok(),
                (SUMS_URL, Ok(sums_for(b"text", None))),
                (DLL_URL, Ok(b"text".to_vec())),
            ],
        ];
        for answers in &wrong {
            let (_t, mods) = folder();
            let asked = RefCell::new(Vec::new());
            let got = install(&pin(), &mods, &mods, net(answers, &asked), || Ok(false));
            assert!(matches!(got, Outcome::Kept(_)), "{got:?}");
            unchanged(&mods);
        }
    }

    #[test]
    fn a_game_started_meanwhile_keeps_both_files() {
        let (_t, mods) = folder();
        let answers = [
            (TAG_URL, Ok(b"test-61".to_vec())),
            (SUMS_URL, Ok(sums_for(SAMPLE, Some(HOST_SAMPLE)))),
            (DLL_URL, Ok(SAMPLE.to_vec())),
            (HOST_URL, Ok(HOST_SAMPLE.to_vec())),
        ];
        let asked = RefCell::new(Vec::new());
        let got = install(&pin(), &mods, &mods, net(&answers, &asked), || Ok(true));
        assert!(matches!(got, Outcome::Kept(_)));
        unchanged(&mods);
    }

    #[test]
    fn without_the_file_nothing_is_pinned() {
        let t = tempfile::tempdir().unwrap();
        let mods = t.path().join("mods");
        let no = || -> Result<bool, String> { panic!("no install") };
        // No sixm-pin.json: the official update runs, as before.
        assert_eq!(
            run(Some(t.path().to_owned()), &mods, &mods, no),
            Pinned::Off
        );
        assert_eq!(run(None, &mods, &mods, no), Pinned::Off);
        // An empty pin_url is the same as no file.
        fs::write(t.path().join(FILE), b"{\"pin_url\":\"\"}").unwrap();
        assert_eq!(
            run(Some(t.path().to_owned()), &mods, &mods, no),
            Pinned::Off
        );
        assert!(!mods.exists());
        // A broken file still skips the official update: the DLLs in place are kept.
        fs::write(t.path().join(FILE), b"{\"pin_url\":\"http://x\"}").unwrap();
        assert_eq!(
            run(Some(t.path().to_owned()), &mods, &mods, no),
            Pinned::Kept
        );
        assert!(!mods.exists());
    }
}
