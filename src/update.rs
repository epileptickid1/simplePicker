//! Replaces this program with a newer one from its releases on GitHub. The number of the newest
//! version and its file are asked for, and nothing is told about you.
//!
//! Whatever happens, there is a program that works: the new one takes the place of the old one in
//! one step, and only after it has shown that it is whole and runs here. Windows that are open go on
//! with the old one.

use std::ffi::OsStr;
use std::fmt::{self, Display, Formatter};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use crate::system::{self, process};

/// A build for a test can look for them elsewhere.
const RELEASES: &str = match option_env!("SPICK_RELEASES") {
    Some(url) => url,
    None => "https://github.com/epileptickid1/simplePicker/releases",
};
/// The sums of all files of a release. The first line has its version: `# simplePicker 2.0.0`.
const SUMS: &str = "SHA256SUMS";
/// The file of this system. Keep `spick` on Linux x86-64 for backward compatibility with v2.0.0.
const FILE: &str = if cfg!(windows) {
    "spick.exe"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "spick-linux-aarch64"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "spick-macos-aarch64"
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "spick-macos-x86_64"
} else {
    "spick"
};
/// What this program says before its version.
const NAME: &str = "simplePicker ";

/// How often it is worth calling `look`.
pub const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);
/// How often GitHub is asked, by all windows together.
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The same if there was no answer.
const AGAIN: Duration = Duration::from_secs(60 * 60);
/// How long a download may take.
const PATIENCE: Duration = Duration::from_secs(15 * 60);
/// How long a program may think about its version.
const A_MOMENT: Duration = Duration::from_secs(10);
/// Without the settings that you may have made for it. A download that has stopped is given up.
const CURL: &str = "-q --fail --silent --show-error --location --connect-timeout 20 --speed-limit 1000 \
    --speed-time 30";
const WGET: &str = "--no-verbose --tries=1 --timeout=20";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Of this program.
    pub fn own() -> Self {
        let version = env!("CARGO_PKG_VERSION").parse();
        version.expect("three numbers in Cargo.toml")
    }
}

impl FromStr for Version {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let mut version = [0; 3];
        let mut numbers = text.split('.');
        for number in &mut version {
            let text = numbers.next().ok_or(())?;
            // The library would take a plus too.
            let is_number = text.bytes().all(|b| b.is_ascii_digit());
            *number = text.parse().ok().filter(|_| is_number).ok_or(())?;
        }
        numbers.next().map_or(Ok(Self(version)), |_| Err(()))
    }
}

impl Display for Version {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// What `spick --version` prints.
pub fn about() -> String {
    format!("{NAME}{}", Version::own())
}

/// `spick update`. Returns what to print.
pub fn now() -> Result<String, String> {
    let installed = system::installed().ok_or("the file of this program is not found")?;
    let file = system::cache()
        .ok_or("home folder not found")?
        .join("update");
    let mut notes = Notes::open(&file)?.ok_or("another window is doing this right now")?;
    let own = Version::own();
    let newest = renew(&installed, own, &fetch, &|text| println!("{text}"))?;
    let _ = notes.write(newest.max(own), Duration::ZERO);
    Ok(match newest > own {
        true => format!("{NAME}{newest} is installed. Windows that are open go on with {own}."),
        false => format!("{NAME}{own} is the newest version."),
    })
}

/// `spick update on` and `spick update off`. Returns what to print.
pub fn set(is_on: bool) -> Result<String, String> {
    let file = switch().ok_or("home folder not found")?;
    let set = || match is_on {
        true => fs::remove_file(&file).or_else(|e| match e.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        }),
        false => {
            fs::create_dir_all(file.parent().unwrap_or(&file))?;
            fs::write(&file, "off\n")
        }
    };
    set().map_err(|e| format!("cannot change {}: {e}", file.display()))?;
    let text = match is_on {
        true => "New versions are installed by themselves.",
        false => "New versions are installed only by \"spick update\".",
    };
    Ok(text.to_owned())
}

/// This file is there only if new versions are not wanted.
fn switch() -> Option<PathBuf> {
    Some(system::settings()?.join("update"))
}

/// If it is time, looks for a new version and installs it. Returns the one that starts next time if
/// it is not this one. If something goes wrong, it says nothing: there will be another time.
pub fn look() -> Option<Version> {
    let installed = system::installed()?;
    // Whoever builds this program does not want to find another one there.
    let mut above = installed.ancestors().skip(2).take(3);
    if cfg!(debug_assertions) || above.any(|dir| dir.join(".rustc_info.json").exists()) {
        return None;
    }
    let mut notes = Notes::open(&system::cache()?.join("update")).ok()??;
    let own = Version::own();
    if notes.is_due() && !switch()?.exists() {
        clean(&installed);
        let (version, ago) = match renew(&installed, own, &fetch, &|_| {}) {
            Ok(newest) => (newest, Duration::ZERO),
            Err(_) => (notes.version.unwrap_or(own), EVERY - AGAIN),
        };
        notes.write(version, ago).ok()?;
    }
    // Another window may have installed it, and you may have gone back to this one since.
    let next = notes.version.filter(|version| *version > own)?;
    (version_of(&installed)? == next).then_some(next)
}

/// A file that all windows share. Its text is the version that was installed last, and its time says
/// when GitHub was asked.
struct Notes {
    file: File,
    version: Option<Version>,
}

impl Notes {
    /// `None` if another window has it.
    fn open(path: &Path) -> Result<Option<Self>, String> {
        let open = || {
            fs::create_dir_all(path.parent().unwrap_or(path))?;
            let mut options = File::options();
            options.create(true).truncate(false).read(true).write(true);
            let mut file = options.open(path)?;
            match file.try_lock() {
                Err(TryLockError::WouldBlock) => return Ok(None),
                locked => locked?,
            }
            // After a power cut there may be anything in it.
            let mut text = Vec::new();
            file.read_to_end(&mut text)?;
            let version = str::from_utf8(&text).ok();
            let version = version.and_then(|text| text.trim().parse().ok());
            Ok(Some(Self { file, version }))
        };
        open().map_err(|e: io::Error| format!("cannot use {}: {e}", path.display()))
    }

    fn is_due(&self) -> bool {
        let asked = self.file.metadata().and_then(|about| about.modified());
        // A time in the future is an error too.
        let passed = asked.ok().and_then(|at| at.elapsed().ok());
        self.version.is_none() || passed.is_none_or(|passed| passed >= EVERY)
    }

    /// `ago` is subtracted from the time.
    fn write(&mut self, version: Version, ago: Duration) -> io::Result<()> {
        self.version = Some(version);
        self.file.rewind()?;
        self.file.set_len(0)?;
        writeln!(self.file, "{version}")?;
        self.file.set_modified(SystemTime::now() - ago)
    }
}

impl Drop for Notes {
    fn drop(&mut self) {
        // To close the file would not be enough on Linux: a program that is just being started has it
        // for a moment too.
        let _ = self.file.unlock();
    }
}

/// Gets something from an address: into a file or, without one, as a result.
type Fetch<'a> = dyn Fn(&str, Option<&Path>) -> Result<Vec<u8>, String> + 'a;

/// Installs the newest version, unless it is there already or this one is newer. Returns the one that
/// is newest.
fn renew(
    installed: &Path,
    own: Version,
    fetch: &Fetch,
    say: &dyn Fn(&str),
) -> Result<Version, String> {
    let sums = fetch(&format!("{RELEASES}/latest/download/{SUMS}"), None)?;
    let (newest, sum) =
        read_sums(&sums).ok_or("the list of files of the last release is broken")?;
    if newest <= own {
        return Ok(newest);
    }
    if !installed.exists() {
        return Err(format!("{} is gone", installed.display()));
    }
    // Another window may have been first, and then it is not this version any more.
    let there = version_of(installed);
    if let Some(there) = there.filter(|there| *there >= newest) {
        return Ok(there);
    }
    let new = beside(installed, "new");
    // It is better to know now than after the download.
    File::create(&new).map_err(|e| format!("cannot write {}: {e}", new.display()))?;
    let install = || {
        say(&format!("Downloading {NAME}{newest}…"));
        fetch(&format!("{RELEASES}/download/v{newest}/{FILE}"), Some(&new))?;
        let failed = |e: io::Error| format!("cannot install {}: {e}", new.display());
        if sha256(&fs::read(&new).map_err(failed)?) != sum {
            return Err("the download is broken".to_owned());
        }
        system::prepare(&new).map_err(failed)?;
        if version_of(&new) != Some(newest) {
            return Err(format!("{NAME}{newest} does not run here"));
        }
        let old = beside(installed, &old_name(there.unwrap_or(own)));
        system::replace(installed, &new, &old).map_err(failed)
    };
    install().inspect_err(|_| drop(fs::remove_file(&new)))?;
    Ok(newest)
}

/// `spick.exe` → `spick-new.exe`.
pub fn beside(program: &Path, what: &str) -> PathBuf {
    let (name, end) = name(program);
    program.with_file_name(format!("{name}-{what}{end}"))
}

/// What `beside` is told for a program that still runs, although a new one has its place.
pub fn old_name(version: Version) -> String {
    format!("{version}-old")
}

/// The name of a program and its extension with the dot, if there is one.
fn name(program: &Path) -> (&str, &str) {
    let name = program.file_name().and_then(OsStr::to_str);
    let name = name.unwrap_or("spick");
    name.split_at(name.rfind('.').unwrap_or(name.len()))
}

/// Removes what the updates before have left. This fails for those programs that still run.
fn clean(installed: &Path) {
    let (name, end) = name(installed);
    let is_left = |file: &OsStr| {
        let what = file.to_str()?.strip_prefix(name)?.strip_prefix('-')?;
        let what = what.strip_suffix(end)?;
        let version = what.strip_suffix("-old").map(str::parse::<Version>);
        Some(what == "new" || matches!(version, Some(Ok(_))))
    };
    let files = installed.parent().and_then(|dir| fs::read_dir(dir).ok());
    for file in files.into_iter().flatten().flatten() {
        if is_left(&file.file_name()) == Some(true) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// The version of a release and the sum of the file for this system.
fn read_sums(text: &[u8]) -> Option<(Version, [u8; 32])> {
    let mut lines = str::from_utf8(text).ok()?.lines();
    let version = lines.next()?.strip_prefix("# ")?.strip_prefix(NAME)?;
    let sum = lines.find_map(|line| {
        line.split_once(char::is_whitespace).filter(|(_, file)| {
            // A star marks a file that is not a text.
            file.trim_start_matches([' ', '*']) == FILE
        })
    });
    let digits = sum?.0.as_bytes();
    let mut sum = [0; 32];
    for (byte, pair) in sum.iter_mut().zip(digits.chunks(2)) {
        *byte = u8::from_str_radix(str::from_utf8(pair).ok()?, 16).ok()?;
    }
    (digits.len() == 64).then_some((version.trim().parse().ok()?, sum))
}

/// What a program says about its version, if it runs here at all.
fn version_of(program: &Path) -> Option<Version> {
    let mut command = Command::new(program);
    let output = run(command.arg("--version"), A_MOMENT).ok()?;
    let text = str::from_utf8(&output).ok()?;
    text.trim().strip_prefix(NAME)?.parse().ok()
}

/// A program of the system does it: a library for this would make simplePicker much larger.
fn fetch(url: &str, file: Option<&Path>) -> Result<Vec<u8>, String> {
    let program = system::downloader().ok_or("neither curl nor wget is found")?;
    let mut command = Command::new(&program);
    if program.ends_with("wget") {
        command.args(WGET.split(' ')).arg("-O");
    } else {
        // No other one, wherever the address leads.
        let protocol = RELEASES.split(':').next().unwrap_or_default();
        command.args(CURL.split_ascii_whitespace());
        command.arg("--proto").arg(format!("={protocol}")).arg("-o");
    }
    command.arg(file.unwrap_or(Path::new("-"))).arg(url);
    run(&mut command, PATIENCE).map_err(|e| format!("cannot get {url}: {e}"))
}

/// Runs a program that is not seen. Returns what it prints.
fn run(command: &mut Command, patience: Duration) -> Result<Vec<u8>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let name = Path::new(command.get_program()).display().to_string();
    let failed = |e: io::Error| format!("cannot start {name}: {e}");
    let (child, _limit) = process::start(command, patience).map_err(failed)?;
    let output = child.wait_with_output().map_err(failed)?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    let reason = errors.lines().rfind(|line| !line.trim().is_empty());
    Err(reason.map_or_else(|| format!("{name}: {}", output.status), str::to_owned))
}

/// <https://csrc.nist.gov/pubs/fips/180-4/upd1/final>
fn sha256(data: &[u8]) -> [u8; 32] {
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    // The data, then a bit, zeros and the number of bits.
    let whole = data.len() - data.len() % 64;
    let mut end = data[whole..].to_vec();
    end.push(0x80);
    end.resize(
        end.len().next_multiple_of(64) + if end.len() > 56 { 64 } else { 0 },
        0,
    );
    let len = end.len();
    end[len - 8..].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());

    let (blocks, _) = data[..whole].as_chunks::<64>();
    let (last, _) = end.as_chunks::<64>();
    for block in blocks.iter().chain(last) {
        let mut w = [0_u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let (a, b) = (w[i - 15], w[i - 2]);
            let a = a.rotate_right(7) ^ a.rotate_right(18) ^ (a >> 3);
            let b = b.rotate_right(17) ^ b.rotate_right(19) ^ (b >> 10);
            let sum = w[i - 16].wrapping_add(w[i - 7]);
            w[i] = sum.wrapping_add(a).wrapping_add(b);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let first = [s, (e & f) ^ (!e & g), K[i], w[i]];
            let first = first.into_iter().fold(h, u32::wrapping_add);
            let s = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let second = s.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (h, g, f, e) = (g, f, e, d.wrapping_add(first));
            (d, c, b, a) = (c, b, a, first.wrapping_add(second));
        }
        for (sum, word) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *sum = sum.wrapping_add(word);
        }
    }
    let mut sum = [0; 32];
    for (bytes, word) in sum.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    sum
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::sources::{TempDir, script};

    const OWN: Version = Version([2, 0, 0]);
    const NEW: Version = Version([2, 1, 0]);

    #[test]
    fn versions_can_be_compared() {
        let version = |text: &str| text.parse::<Version>();
        assert_eq!(version("2.10.0"), Ok(Version([2, 10, 0])));
        assert!(version("2.10.0") > version("2.9.9") && NEW > OWN);
        assert_eq!(version("2.10.0").unwrap().to_string(), "2.10.0");
        for bad in [
            "",
            "2",
            "2.1",
            "2.1.0.0",
            "2.1.x",
            "2.+1.0",
            "v2.1.0",
            "2.1.4294967296",
            "2..0",
        ] {
            assert_eq!(version(bad), Err(()), "{bad}");
        }
        assert_eq!(about(), format!("simplePicker {}", Version::own()));
    }

    fn hex(sum: [u8; 32]) -> String {
        sum.map(|byte| format!("{byte:02x}")).concat()
    }

    #[test]
    fn reckons_sums() {
        // From the standard and from `sha256sum`.
        for (text, sum) in [
            (
                "",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                "abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ] {
            assert_eq!(hex(sha256(text.as_bytes())), sum, "{text}");
        }
        let million = "a".repeat(1_000_000);
        let sum = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0";
        assert_eq!(hex(sha256(million.as_bytes())), sum);
        // Everything has a place at each end of a block.
        let sums: Vec<_> = (0..200).map(|len| sha256(&vec![b'x'; len])).collect();
        assert!((0..200).all(|n| !sums[..n].contains(&sums[n])));
    }

    #[test]
    fn reads_the_list_of_a_release() {
        let sum = hex(sha256(b"abc"));
        let other = "0".repeat(64);
        let wrong = if FILE == "spick" {
            "spick.exe"
        } else {
            "spick"
        };
        let list = |head: &str, sum: &str| {
            format!("{head}\n{other}  {wrong}\n{sum} *{FILE}\n").into_bytes()
        };
        let read = read_sums(&list("# simplePicker 2.1.0", &sum));
        assert_eq!(read, Some((NEW, sha256(b"abc"))));
        for (head, sum) in [
            ("# simplePicker", &*sum),
            ("# simplePicker 2.1", &sum),
            ("<html>", &sum),
            ("# simplePicker 2.1.0", &sum[1..]),
            ("# simplePicker 2.1.0", &format!("{sum}00")),
            ("# simplePicker 2.1.0", &sum.replace('a', "ы")),
            ("# simplePicker 2.1.0", ""),
        ] {
            assert_eq!(read_sums(&list(head, sum)), None, "{head} {sum}");
        }
        assert_eq!(read_sums(b"# simplePicker 2.1.0\n"), None);
        assert_eq!(read_sums(b"\0\xff"), None);
    }

    /// A made-up program with this version.
    fn program(dir: &TempDir, name: &str, version: &str) -> PathBuf {
        script(dir, name, &format!("echo simplePicker {version}"))
    }

    /// An update from 2.0.0 with the answers of a made-up GitHub: the version of the release, its
    /// program and the sum of it. Also returns the addresses.
    fn update(
        installed: &Path,
        [release, program]: [&str; 2],
        sum: Option<[u8; 32]>,
    ) -> (Result<Version, String>, Vec<String>) {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let folder = TempDir::new(&format!("update-github-{count}"));
        let program = fs::read(self::program(&folder, "release", program)).unwrap();
        let sum = hex(sum.unwrap_or(sha256(&program)));
        let asked = RefCell::new(Vec::new());
        let fetch = |url: &str, file: Option<&Path>| {
            asked.borrow_mut().push(url.replace(RELEASES, ""));
            let Some(file) = file else {
                return Ok(format!("# simplePicker {release}\n{sum}  {FILE}\n").into_bytes());
            };
            crate::system::tests::put_program(file, &program);
            Ok(Vec::new())
        };
        let result = renew(installed, OWN, &fetch, &|_| {});
        (result, asked.into_inner())
    }

    #[test]
    fn installs_a_newer_version() {
        let dir = TempDir::new("update");
        let installed = program(&dir, "spick", "2.0.0");
        let list = "/latest/download/SHA256SUMS".to_owned();
        for release in ["2.0.0", "1.9.9"] {
            let (result, asked) = update(&installed, [release, release], None);
            assert_eq!(result, Ok(release.parse().unwrap()));
            assert_eq!(asked, [&*list]);
        }
        assert_eq!(version_of(&installed), Some(OWN));

        let (result, asked) = update(&installed, ["2.1.0", "2.1.0"], None);
        assert_eq!(result, Ok(NEW));
        assert_eq!(asked, [list.clone(), format!("/download/v2.1.0/{FILE}")]);
        assert_eq!(version_of(&installed), Some(NEW));
        let new = beside(&installed, "new");
        assert!(!new.exists());
        // A window that is still open needs the old one. Linux keeps it without a name.
        let old = beside(&installed, "2.0.0-old");
        assert_eq!(old.exists(), cfg!(windows));

        // This window is still the old one, but there is nothing to do.
        assert_eq!(
            update(&installed, ["2.1.0", "2.1.0"], None),
            (Ok(NEW), vec![list])
        );
        // Something of yours has a similar name.
        let yours = beside(&installed, "my-old");
        for file in [&new, &old, &yours] {
            fs::write(file, "").unwrap();
        }
        clean(&installed);
        assert!(!new.exists() && !old.exists() && yours.exists() && installed.exists());
    }

    #[test]
    fn a_broken_release_changes_nothing() {
        let dir = TempDir::new("update-broken");
        let installed = program(&dir, "spick", "2.0.0");
        for (program, sum, expected) in [
            ("2.1.0", Some([0; 32]), "the download is broken"),
            ("2.0.9", None, "simplePicker 2.1.0 does not run here"),
            ("", None, "simplePicker 2.1.0 does not run here"),
        ] {
            let (result, _) = update(&installed, ["2.1.0", program], sum);
            assert_eq!(result, Err(expected.to_owned()));
            assert_eq!(version_of(&installed), Some(OWN));
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        }
        let (result, _) = update(&installed, ["<html>", ""], None);
        assert_eq!(
            result.unwrap_err(),
            "the list of files of the last release is broken"
        );
        let offline = |_: &str, _: Option<&Path>| Err("no network".to_owned());
        assert_eq!(
            renew(&installed, OWN, &offline, &|_| {}),
            Err("no network".to_owned())
        );

        // There is no such folder, and nobody has asked for the file.
        let (result, asked) = update(&dir.0.join("gone/spick"), ["2.1.0", "2.1.0"], None);
        assert!(result.unwrap_err().ends_with("spick is gone"));
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn one_window_at_a_time_asks_and_seldom() {
        let dir = TempDir::new("update-notes");
        let file = dir.0.join("new folder").join("update");
        let mut notes = Notes::open(&file).unwrap().unwrap();
        assert!(notes.is_due() && notes.version.is_none());
        // Another window.
        assert!(Notes::open(&file).unwrap().is_none());
        notes.write(NEW, Duration::ZERO).unwrap();
        assert!(!notes.is_due());
        drop(notes);
        let mut notes = Notes::open(&file).unwrap().unwrap();
        assert_eq!(notes.version, Some(NEW));
        assert!(!notes.is_due());
        // There was no answer the last time.
        notes.write(OWN, EVERY - AGAIN).unwrap();
        assert!(!notes.is_due());
        notes.write(OWN, EVERY).unwrap();
        assert!(notes.is_due());
        // The clock was wrong.
        let later = SystemTime::now() + EVERY;
        notes.file.set_modified(later).unwrap();
        assert!(notes.is_due());
        drop(notes);
        // After a power cut.
        fs::write(&file, "\0\0\0\0\0\0").unwrap();
        assert!(Notes::open(&file).unwrap().unwrap().is_due());
        // It cannot be made there.
        assert!(Notes::open(&file.join("update")).is_err());
    }

    #[test]
    fn says_why_a_program_has_failed() {
        let dir = TempDir::new("update-run");
        let run = |lines: &str| run(&mut Command::new(script(&dir, "tool", lines)), A_MOMENT);
        assert_eq!(run("echo fine").unwrap().trim_ascii(), b"fine");
        let error = run("echo first>&2\necho last>&2\nexit 3").unwrap_err();
        assert_eq!(error.trim(), "last");
        assert!(run("exit 3").unwrap_err().ends_with(": 3"));
        let error = super::run(&mut Command::new(dir.0.join("gone")), A_MOMENT);
        assert!(error.unwrap_err().starts_with("cannot start "));
    }
}
