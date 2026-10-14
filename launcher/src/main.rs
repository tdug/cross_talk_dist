//! Downloads (once) and runs the production `cross_talk` binary for this
//! platform. This repo ships no plugin source - only this launcher and the
//! Claude Code plugin manifest. See the repo's README.
//!
//! On POSIX, `scripts/cross_talk_dist` is a plain shebang shell script instead
//! (the kernel execs it directly, so no compiled launcher is needed there).
//! This binary exists because Windows has no equivalent - `CreateProcess`
//! doesn't interpret shebangs - so it's built for `windows-latest` in CI and
//! named `cross_talk_dist.exe`, matching the script's unqualified name (the
//! same `.mcp.json`/`hooks/hooks.json` path resolves to either on its own
//! platform).
//!
//! Pinned to the cross_talk release this checkout tracks. Bump [`VERSION`]
//! alongside a new release to pick up a newer binary.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

const VERSION: &str = "0.2.0";
const BASE_URL: &str = "https://cross-talk-releases.s3.us-east-2.amazonaws.com";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let bin_path = match ensure_downloaded() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("cross_talk: {err}");
            return ExitCode::FAILURE;
        }
    };

    run(&bin_path, &args)
}

fn platform() -> Option<&'static str> {
    platform_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Matches `release.yml`'s `platform` naming in the parent `cross_talk`
/// repo - the four targets its matrix build publishes.
fn platform_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("windows", "x86_64") => Some("windows-x86_64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        ("macos", "x86_64") => Some("macos-x86_64"),
        _ => None,
    }
}

fn exe_suffix() -> &'static str {
    if cfg!(windows) {
        ".exe"
    } else {
        ""
    }
}

/// Where [`VERSION`]'s release artifact for `platform` lives.
fn download_url(platform: &str) -> String {
    format!(
        "{BASE_URL}/v{VERSION}/cross_talk-v{VERSION}-{platform}{}",
        exe_suffix()
    )
}

/// The cached binary's path, downloading it first if this is the first run
/// on this machine for this [`VERSION`].
fn ensure_downloaded() -> Result<PathBuf, String> {
    let platform = platform().ok_or_else(|| {
        format!(
            "unsupported platform: {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    let cache_dir = dirs::cache_dir()
        .ok_or("can't find this platform's cache directory")?
        .join("cross_talk_dist")
        .join(format!("v{VERSION}"));
    let bin_path = cache_dir.join(format!("cross_talk{}", exe_suffix()));

    if bin_path.is_file() {
        return Ok(bin_path);
    }

    fetch_to(&download_url(platform), &cache_dir, &bin_path)?;
    Ok(bin_path)
}

/// Downloads `url` into `dest` (inside `dir`, which must already be
/// creatable), via a sibling temp file so a failed/interrupted download
/// never leaves a partial file at `dest`. Marks it executable on Unix.
fn fetch_to(url: &str, dir: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|err| format!("can't create {dir:?}: {err}"))?;

    let response = ureq::get(url)
        .call()
        .map_err(|err| format!("downloading {url}: {err}"))?;

    let tmp_path = dir.join(format!(
        "{}.tmp.{}",
        dest.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    {
        let mut tmp_file = fs::File::create(&tmp_path)
            .map_err(|err| format!("can't create {tmp_path:?}: {err}"))?;
        std::io::copy(&mut response.into_reader(), &mut tmp_file)
            .map_err(|err| format!("downloading {url}: {err}"))?;
        tmp_file
            .flush()
            .map_err(|err| format!("downloading {url}: {err}"))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))
            .map_err(|err| format!("can't make {tmp_path:?} executable: {err}"))?;
    }

    fs::rename(&tmp_path, dest).map_err(|err| format!("can't install {dest:?}: {err}"))
}

/// The immediate OS parent PID of the current process, or `0` if it can't
/// be determined.
#[cfg(windows)]
fn current_parent_pid() -> u32 {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut system = System::new();
    let pid = Pid::from_u32(std::process::id());
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system
        .process(pid)
        .and_then(|process| process.parent())
        .map(Pid::as_u32)
        .unwrap_or(0)
}

/// Runs the downloaded binary in this process's place. On Unix this truly
/// replaces the process image (`exec`), so the binary's OS parent stays
/// whatever launched this launcher - normally `claude` itself. Windows has
/// no equivalent, so there we spawn it as a child instead and forward our
/// own parent PID through `CROSS_TALK_PARENT_PID`, which `cross_talk`
/// accepts as an override for exactly this reason.
#[cfg(unix)]
fn run(bin_path: &std::path::Path, args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(bin_path).args(args).exec();
    eprintln!("cross_talk: failed to run {bin_path:?}: {err}");
    ExitCode::FAILURE
}

#[cfg(windows)]
fn run(bin_path: &std::path::Path, args: &[String]) -> ExitCode {
    let parent_pid = current_parent_pid();
    match std::process::Command::new(bin_path)
        .args(args)
        .env("CROSS_TALK_PARENT_PID", parent_pid.to_string())
        .status()
    {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(err) => {
            eprintln!("cross_talk: failed to run {bin_path:?}: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    #[test]
    fn download_url_matches_release_yml_naming() {
        assert_eq!(
            download_url("linux-x86_64"),
            format!(
                "{BASE_URL}/v{VERSION}/cross_talk-v{VERSION}-linux-x86_64{}",
                exe_suffix()
            )
        );
    }

    #[test]
    fn platform_for_covers_every_release_yml_target() {
        assert_eq!(platform_for("linux", "x86_64"), Some("linux-x86_64"));
        assert_eq!(platform_for("windows", "x86_64"), Some("windows-x86_64"));
        assert_eq!(platform_for("macos", "aarch64"), Some("macos-arm64"));
        assert_eq!(platform_for("macos", "x86_64"), Some("macos-x86_64"));
        assert_eq!(platform_for("linux", "aarch64"), None);
        assert_eq!(platform_for("freebsd", "x86_64"), None);
    }

    /// A single-request HTTP/1.0 server on an ephemeral port, serving one
    /// fixed body to the first connection it accepts.
    fn serve_once(body: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            use std::io::Write as _;
            stream.write_all(response.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        format!("http://{addr}/fake-binary")
    }

    #[test]
    fn fetch_to_downloads_and_installs_executable() {
        let url = serve_once(b"#!/bin/sh\necho hi\n");
        let dir = std::env::temp_dir().join(format!("cross_talk_dist_test_{}", std::process::id()));
        let dest = dir.join("cross_talk");

        fetch_to(&url, &dir, &dest).unwrap();

        let mut contents = String::new();
        fs::File::open(&dest)
            .unwrap()
            .read_to_string(&mut contents)
            .unwrap();
        assert_eq!(contents, "#!/bin/sh\necho hi\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "expected the executable bits set");
        }

        fs::remove_dir_all(&dir).unwrap();
    }
}
