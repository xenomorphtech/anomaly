//! Spoken notices: the frontend reads daemon notices aloud through a Kokoro
//! text-to-speech server.
//!
//! The server speaks the OpenAI-style `POST /v1/audio/speech` API — either
//! `tts/kokoro_server.py` from this repo or Kokoro-FastAPI, on port 8880.
//! Speech plays in the frontend, where the commander is listening; the server
//! is always reached on the daemon's host (the address the frontend connected
//! to), port 8880.
//!
//! One background thread synthesizes and plays lines in order. It keeps a
//! short queue (a burst of reports drops the oldest lines rather than talking
//! for minutes) and `hush` cuts the current line off.
//!
//! Env:
//!   COMMANDER_TTS_VOICE   voice id (default af_heart); also settable at runtime
//!   COMMANDER_TTS_PLAYER  command that plays a wav file given as its last
//!                         argument (default: first of pw-play, paplay, aplay,
//!                         afplay, ffplay found on PATH; on Windows, PowerShell's
//!                         Media.SoundPlayer, which every install has)

use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 8880;
pub const DEFAULT_VOICE: &str = "af_heart";
/// lines waiting beyond this are dropped, oldest first
const MAX_QUEUE: usize = 3;
/// longest line sent to the server; reports are cut at a sentence before this
const MAX_CHARS: usize = 320;

enum Msg {
    Say(String),
    Hush,
    Voice(String),
}

/// what the worker last saw, for the topbar chip and `/state`
#[derive(Default, Clone)]
pub struct Status {
    pub speaking: bool,
    pub queued: usize,
    /// the last failure (server unreachable, no player, …); cleared by a success
    pub err: Option<String>,
    pub spoken: u64,
}

pub struct Tts {
    tx: Sender<Msg>,
    status: Arc<Mutex<Status>>,
    pub url: String,
    pub voice: String,
}

impl Tts {
    /// `daemon` is the daemon's base url; Kokoro is reached on its host
    pub fn spawn(voice: String, daemon: &str) -> Self {
        let url = kokoro_url(daemon);
        let voice = std::env::var("COMMANDER_TTS_VOICE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(if voice.is_empty() { DEFAULT_VOICE.into() } else { voice });
        let (tx, rx) = channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let (u, v, st) = (url.clone(), voice.clone(), status.clone());
        std::thread::Builder::new()
            .name("tts".into())
            .spawn(move || worker(rx, u, v, st))
            .expect("spawn tts thread");
        Tts { tx, status, url, voice }
    }

    pub fn say(&self, text: &str) {
        let line = speakable(text);
        if !line.is_empty() {
            let _ = self.tx.send(Msg::Say(line));
        }
    }

    /// stop the current line and drop everything queued
    pub fn hush(&self) {
        let _ = self.tx.send(Msg::Hush);
    }

    pub fn set_voice(&mut self, voice: &str) {
        self.voice = voice.to_string();
        let _ = self.tx.send(Msg::Voice(voice.to_string()));
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

fn worker(rx: Receiver<Msg>, url: String, mut voice: String, status: Arc<Mutex<Status>>) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(2))
        .timeout_read(Duration::from_secs(60))
        .build();
    let player = player();
    let wav = std::env::temp_dir().join(format!("commander-tts-{}.wav", std::process::id()));
    let mut queue: VecDeque<String> = VecDeque::new();
    let set = |f: &dyn Fn(&mut Status)| {
        if let Ok(mut s) = status.lock() {
            f(&mut s);
        }
    };
    loop {
        // block until there is something to say
        while queue.is_empty() {
            match rx.recv() {
                Ok(m) => take(m, &mut queue, &mut voice),
                Err(_) => return,
            }
        }
        while let Ok(m) = rx.try_recv() {
            take(m, &mut queue, &mut voice);
        }
        let Some(line) = queue.pop_front() else { continue };
        set(&|s| {
            s.speaking = true;
            s.queued = queue.len();
        });
        let audio = synth(&agent, &url, &voice, &line);
        let res = audio.and_then(|bytes| {
            std::fs::write(&wav, &bytes).map_err(|e| format!("write {}: {}", wav.display(), e))?;
            let Some(cmd) = &player else {
                return Err("no audio player found (set COMMANDER_TTS_PLAYER)".into());
            };
            play(cmd, &wav)
        });
        match res {
            Ok(mut child) => {
                // poll the player so a hush (or a burst of new lines) is seen at once
                let mut hushed = false;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) => {}
                    }
                    match rx.recv_timeout(Duration::from_millis(40)) {
                        Ok(Msg::Hush) => {
                            queue.clear();
                            hushed = true;
                        }
                        Ok(m) => take(m, &mut queue, &mut voice),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => hushed = true,
                    }
                    if hushed {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
                set(&|s| {
                    s.err = None;
                    s.spoken += 1;
                });
            }
            Err(e) => {
                eprintln!("tts: {}", e);
                set(&|s| s.err = Some(e.clone()));
            }
        }
        set(&|s| {
            s.speaking = false;
            s.queued = queue.len();
        });
    }
}

/// the daemon's url with the Kokoro port: http://192.168.2.7:7700 →
/// http://192.168.2.7:8880 ([v6] hosts keep their brackets)
pub fn kokoro_url(daemon: &str) -> String {
    let rest = daemon.split_once("://").map_or(daemon, |(_, r)| r);
    let hostport = rest.split('/').next().unwrap_or("");
    let host = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && (!h.contains(':') || h.ends_with(']')) => h,
        _ => hostport,
    };
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    format!("http://{}:{}", host, DEFAULT_PORT)
}

/// fold one message into the queue
fn take(m: Msg, queue: &mut VecDeque<String>, voice: &mut String) {
    match m {
        Msg::Say(s) => {
            queue.push_back(s);
            while queue.len() > MAX_QUEUE {
                queue.pop_front();
            }
        }
        Msg::Hush => queue.clear(),
        Msg::Voice(v) => *voice = v,
    }
}

fn synth(agent: &ureq::Agent, url: &str, voice: &str, text: &str) -> Result<Vec<u8>, String> {
    let body = serde_json::json!({
        "model": "kokoro",
        "input": text,
        "voice": voice,
        "response_format": "wav",
        "speed": 1.0,
    })
    .to_string();
    let resp = agent
        .post(&format!("{}/v1/audio/speech", url))
        .set("Content-Type", "application/json")
        .send_string(&body)
        .map_err(|e| match e {
            ureq::Error::Status(code, r) => {
                // both servers answer {"error": ..} (Kokoro-FastAPI nests it under "detail")
                let body = r.into_string().unwrap_or_default();
                let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                let msg = v["error"].as_str().or(v["detail"]["message"].as_str()).or(v["detail"].as_str());
                format!("kokoro {}: {}", code, msg.unwrap_or(body.trim()).chars().take(160).collect::<String>())
            }
            e => format!("kokoro unreachable at {}: {}", url, e),
        })?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(64 << 20)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("kokoro read: {}", e))?;
    if bytes.len() < 44 {
        return Err("kokoro returned no audio".into());
    }
    Ok(bytes)
}

/// the player command, as argv without the file. an empty argv is the
/// built-in Windows player (see `play`).
fn player() -> Option<Vec<String>> {
    if let Ok(cmd) = std::env::var("COMMANDER_TTS_PLAYER") {
        let argv: Vec<String> = cmd.split_whitespace().map(String::from).collect();
        if !argv.is_empty() {
            return Some(argv);
        }
    }
    if cfg!(windows) {
        return Some(vec![]);
    }
    let candidates: &[&[&str]] = &[
        &["pw-play"],
        &["paplay"],
        &["aplay", "-q"],
        &["afplay"],
        &["ffplay", "-nodisp", "-autoexit", "-loglevel", "quiet"],
    ];
    candidates
        .iter()
        .find(|c| on_path(c[0]))
        .map(|c| c.iter().map(|s| s.to_string()).collect())
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH").map_or(false, |p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

fn play(argv: &[String], wav: &Path) -> Result<Child, String> {
    let mut cmd = if argv.is_empty() {
        // Windows: PlaySync blocks until the line is spoken, so killing the
        // process (hush) stops it. the path goes inside the script as a
        // single-quoted literal: one argument, no re-tokenizing of spaces
        let path = wav.display().to_string().replace('\'', "''");
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("(New-Object System.Media.SoundPlayer '{}').PlaySync()", path));
        c
    } else {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]).arg(wav);
        c
    };
    #[cfg(windows)]
    {
        // no console window flashing up for every line
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("player {}: {}", argv.first().map_or("powershell", |s| s.as_str()), e))
}

/// a notice line as something worth hearing: no glyphs, no markup, no token
/// counts, no paths read out character by character, at most a few sentences
pub fn speakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        // token tallies and timestamps are for the eyes
        if word == "tok" || word == "·" || is_clock(word) {
            continue;
        }
        let w: String = word
            .chars()
            .filter(|c| c.is_alphanumeric() || " .,:;!?'\"()-/%".contains(*c))
            .collect();
        let w = w.trim_matches(|c: char| c == '-' || c == '/');
        if w.is_empty() {
            continue;
        }
        // a long path or url reads as noise: keep its last component
        let w = if w.matches('/').count() >= 2 { w.rsplit('/').next().unwrap_or(w) } else { w };
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    // drop a trailing token count ("... 12345")
    if let Some((head, tail)) = out.rsplit_once(' ') {
        if tail.chars().all(|c| c.is_ascii_digit()) && tail.len() >= 3 {
            out = head.to_string();
        }
    }
    if out.chars().count() <= MAX_CHARS {
        return out;
    }
    // cut at the last sentence end that fits, else at a word
    let cut: String = out.chars().take(MAX_CHARS).collect();
    match cut.rfind(|c| c == '.' || c == '!' || c == '?') {
        Some(i) if i > MAX_CHARS / 3 => cut[..=i].to_string(),
        _ => match cut.rfind(' ') {
            Some(i) => format!("{}…", &cut[..i]),
            None => cut,
        },
    }
}

fn is_clock(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 4 && b.len() <= 8 && w.contains(':') && w.chars().all(|c| c.is_ascii_digit() || c == ':')
}

#[cfg(test)]
mod tests {
    use super::{kokoro_url, speakable};

    #[test]
    fn kokoro_lives_on_the_daemons_host() {
        assert_eq!(kokoro_url("http://192.168.2.7:7700"), "http://192.168.2.7:8880");
        assert_eq!(kokoro_url("http://127.0.0.1:7700"), "http://127.0.0.1:8880");
        assert_eq!(kokoro_url("http://box.lan"), "http://box.lan:8880");
        assert_eq!(kokoro_url("http://[::1]:7700"), "http://[::1]:8880");
        assert_eq!(kokoro_url("http://[::1]"), "http://[::1]:8880");
    }

    #[test]
    fn strips_glyphs_and_tallies() {
        assert_eq!(speakable("📡 alpha · 14:02"), "alpha");
        assert_eq!(speakable("DONE: wired the parser · 18234 tok"), "DONE: wired the parser");
        assert_eq!(speakable("⌂ BASE ESTABLISHED · 09:15 Albion"), "BASE ESTABLISHED Albion");
        assert_eq!(speakable("edited /home/me/proj/src/main.rs"), "edited main.rs");
    }

    #[test]
    fn cuts_long_lines_at_a_sentence() {
        let long = format!("{} Second sentence here. {}", "word ".repeat(30), "more ".repeat(80));
        let s = speakable(&long);
        assert!(s.ends_with("here."), "{s}");
    }
}
