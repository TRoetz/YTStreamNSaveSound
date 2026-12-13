//! Locating and invoking yt-dlp.

use crate::util::find_on_path;
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub struct YtDlp {
    program: PathBuf,
    base_args: Vec<String>,
    cookies_from_browser: Option<String>,
    js_runtime: Option<String>,
}

impl YtDlp {
    /// Find a usable yt-dlp: PATH executable -> pip `--user` Scripts dir ->
    /// `python -m yt_dlp` / `py -m yt_dlp`. When `cookies_from_browser` is set,
    /// every invocation gains `--cookies-from-browser <value>`, enabling
    /// login-required or age-restricted content.
    pub fn resolve(cookies_from_browser: Option<String>) -> Result<Self> {
        let (program, base_args) = if let Some(p) = find_on_path("yt-dlp") {
            (p, vec![])
        } else if let Some(p) = find_pip_user_scripts() {
            (p, vec![])
        } else {
            let mut found: Option<(PathBuf, Vec<String>)> = None;
            for py in ["python", "py", "python3"] {
                if let Some(p) = find_on_path(py) {
                    let ok = Command::new(&p)
                        .args(["-m", "yt_dlp", "--version"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if ok {
                        found = Some((p, vec!["-m".to_string(), "yt_dlp".to_string()]));
                        break;
                    }
                }
            }
            match found {
                Some(f) => f,
                None => bail!(
                    "yt-dlp not found. Install it with `pip install yt-dlp` or download \
                     yt-dlp.exe from https://github.com/yt-dlp/yt-dlp/releases"
                ),
            }
        };
        let mut js_runtime = None;
        for rt in &["node", "deno"] {
            if find_on_path(rt).is_some() {
                js_runtime = Some(rt.to_string());
                break;
            }
        }
        Ok(Self {
            program,
            base_args,
            cookies_from_browser,
            js_runtime,
        })
    }

    fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.base_args);
        if let Some(browser) = &self.cookies_from_browser {
            c.args(["--cookies-from-browser", browser]);
        }
        if let Some(rt) = &self.js_runtime {
            // Current YouTube requires solving JS challenges (signature/"n")
            // using a downloaded challenge-solver script run on a JS runtime.
            c.args(["--js-runtimes", rt]);
            c.args(["--remote-components", "ejs:github"]);
        }
        c
    }

    /// Download the best audio for `url` into `out_template` (a yt-dlp output
    /// template). With `audio_format` set, extracts/transcodes via ffmpeg
    /// (`-x --audio-format`). Progress goes to the inherited stderr.
    pub fn download_cmd(&self, url: &str, out_template: &str, audio_format: Option<&str>) -> Command {
        let mut c = self.command();
        c.args(["-f", "bestaudio/best", "--no-playlist"]);
        if let Some(fmt) = audio_format {
            c.args(["-x", "--audio-format", fmt]);
        }
        c.args(["-o", out_template, url]);
        c.stderr(Stdio::inherit());
        c
    }

    /// Stream the best audio for `url` to stdout so it can be piped into
    /// ffmpeg for decoding.
    pub fn stream_cmd(&self, url: &str) -> Command {
        let mut c = self.command();
        c.args([
            "-f",
            "bestaudio/best",
            "--no-playlist",
            "-o",
            "-",
            url,
        ]);
        c.stdout(Stdio::piped()).stderr(Stdio::inherit());
        c
    }

    /// Query the video title (best-effort; used to name the recording).
    ///
    /// Bounded by a timeout so a stalled yt-dlp can never hang the whole
    /// watch; on failure the caller falls back to a timestamp filename.
    /// Uses `--print title` (the `after_move:` field variant can stall).
    pub fn title(&self, url: &str) -> Option<String> {
        use std::io::Read;
        use std::time::{Duration, Instant};

        let mut child = self
            .command()
            .args(["--print", "title", "--no-playlist", url])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let start = Instant::now();
        let limit = Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    break;
                }
                Ok(None) if start.elapsed() < limit => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }

        let mut buf = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_string(&mut buf);
        }
        buf.lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|t| t.to_string())
    }
}

/// Windows pip `--user` install location: `%APPDATA%\Python\PythonXY\Scripts\yt-dlp.exe`.
fn find_pip_user_scripts() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let py_dir = PathBuf::from(&appdata).join("Python");
    let mut entries: Vec<_> = std::fs::read_dir(&py_dir).ok()?.filter_map(|e| e.ok()).collect();
    // Prefer the newest PythonXY directory.
    entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    for e in entries {
        let cand = e.path().join("Scripts").join("yt-dlp.exe");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Keep the yt-dlp child's stderr visible but fail loudly if it cannot spawn.
pub fn spawn_inherit(mut c: Command, what: &str) -> Result<std::process::Child> {
    c.stderr(Stdio::inherit());
    c.spawn().with_context(|| format!("failed to launch {what}"))
}