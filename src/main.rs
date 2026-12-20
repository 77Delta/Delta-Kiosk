// tao  -> makes the OS window and runs the event loop
// wry  -> puts a webview in that window (HTML does the video + overlay layout)
// sysinfo / serde / toml -> read hardware info and config.toml
// Windows release builds: no black console window.
// `#![...]` = attribute for the whole crate. `cfg_attr` = apply it only if the condition is true.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{borrow::Cow, collections::HashSet, error::Error, fs, process::Command};
use serde::Deserialize;
use sysinfo::{DiskKind, Disks, System};
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    window::{Fullscreen, WindowBuilder},
};
use wry::{http::Response, WebViewBuilder};

// Only compiled on Linux: its GTK windows need two extra helper traits.
#[cfg(target_os = "linux")]
use {tao::platform::unix::WindowExtUnix, wry::WebViewBuilderExtUnix};

const VIDEO: &str = "video.mp4";
// `include_str!` = copies the file into the binary at compile time.
const HTML: &str = include_str!("index.html");
// Windows webviews write custom protocols as http://name.localhost instead.
const URL: &str = if cfg!(windows) { "http://kiosk.localhost/" } else { "kiosk://localhost/" };

#[derive(Deserialize)]
struct Config {
    price: f64,
}

// `Box<dyn Error>` = "some error type, I don't care which". It lets `?` work on mixed errors.
fn main() -> Result<(), Box<dyn Error>> {
    // `?` = "if this failed, return the error from main now; otherwise unwrap the value".
    // `&` = borrow: read_to_string's result is lent to from_str, not given away.
    let cfg: Config = toml::from_str(&fs::read_to_string("config.toml")?)?;
    // Ownership: each value has ONE owner and is freed when the owner goes away.
    // The webview handler below must live forever ('static), so we `leak` the data on purpose:
    // leak = never free it. Fine for a kiosk that runs until power-off, and it avoids copies.
    let video: &'static [u8] = Box::leak(fs::read(VIDEO)?.into_boxed_slice());
    let page: &'static str = Box::leak(build_page(cfg.price).into_boxed_str());
    // Event loop = the program's heart: OS sends events (key, focus, close...), we react.
    let event_loop = EventLoop::new();

    let window = WindowBuilder::new() // "Builder pattern": chain settings, then .build()
        .with_title("Delta Kiosk")
        .with_decorations(false) // No title bar, no X / minimize / maximize buttons.
        .with_fullscreen(Some(Fullscreen::Borderless(None))) // Fill the current screen.
        .with_always_on_top(true)
        .with_resizable(false)
        .with_closable(false)
        .build(&event_loop)?;
    window.set_cursor_visible(false);

    let builder = WebViewBuilder::new().with_url(URL).with_custom_protocol(
        "kiosk".into(),
        // A closure = inline anonymous function. `move` = it takes ownership of what it uses.
        move |_id, req| match req.uri().path() {
            "/video" => serve_video(req.headers().get("range").and_then(|v| v.to_str().ok()), video),
            _ => Response::builder()
                .header("Content-Type", "text/html; charset=utf-8")
                .body(Cow::Borrowed(page.as_bytes()))
                .unwrap(), // unwrap = crash if error.
        },
    );

    // `let _x` = "keep this alive, but I don't use it". Dropping the webview would close it.
    // `#[cfg(...)]` picks code per OS at compile time.
    #[cfg(not(target_os = "linux"))]
    let _webview = builder.build(&window)?;
    #[cfg(target_os = "linux")]
    let _webview = builder.build_gtk(window.default_vbox().unwrap())?;

    // `run` never returns (`!` type). Alt+F4 / window close = a CloseRequested event.
    // We never handle it, and never set ControlFlow::Exit, so the app simply stays open.
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait; // Sleep until the next event.
        // `if let` = run the block only if the value matches this pattern.
        // Lost focus (e.g. a popup stole it)? Take it back.
        if let Event::WindowEvent { event: WindowEvent::Focused(false), .. } = event {
            window.set_focus();
        }
    });
}

// Fill the HTML template. `&str` = borrowed text; `String` = owned, growable text.
fn build_page(price: f64) -> String {
    let score = system_score();
    let score_color = if score >= 7.0 {
        "#45d483" // green
    } else if score >= 4.0 {
        "#ffd166" // amber
    } else {
        "#ff6b6b" // red
    };

    let specs_html: String = specs()
    .iter()
    .map(|(label, value)| format!("<h2>{label}</h2><p>{}</p>", esc(value)))
    .collect();

    let score_html = format!(
        r#"<h2>Puntuación:</h2><p class="score" style="color:{score_color}">{score:.1}/10</p>"#
    );

    HTML.replace("{{SPECS}}", &format!("{specs_html}{score_html}"))
    .replace("{{PRICE}}", &format!("{price} €"))
}


// Escape HTML special characters so hardware names can't break the page.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

// Browsers ask for video in chunks ("Range" header) so they can seek and loop. We answer them.
fn serve_video(range: Option<&str>, video: &'static [u8]) -> Response<Cow<'static, [u8]>> {
    let last = video.len() - 1;
    // Option = "maybe a value" (Some / None). Rust has no null; this is how absence is modeled.
    // Header looks like "bytes=100-" or "bytes=100-500".
    let parsed = range.and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.split_once('-'));
    // Type written out on purpose: Rust must know the number type before we call `.min()`.
    let (status, start, end): (u16, usize, usize) = match parsed {
        Some((s, e)) => (206, s.parse().unwrap_or(0), e.parse().unwrap_or(last).min(last)),
        None => (200, 0, last),
    };
    let start = start.min(end);
    let mut resp = Response::builder()
        .status(status)
        .header("Content-Type", "video/mp4")
        .header("Accept-Ranges", "bytes");
    if status == 206 {
        resp = resp.header("Content-Range", format!("bytes {start}-{end}/{}", video.len()));
    }
    // `&video[a..=b]` = a slice: a view into the data, no copy. Cow::Borrowed keeps it a view.
    resp.body(Cow::Borrowed(&video[start..=end])).unwrap()
}

// System info
// Every detector returns plain text and falls back to something sensible, never crashes.
fn specs() -> Vec<(&'static str, String)> {
    // `Result` = Ok(value) or Err(error). `expect` = unwrap Ok, or crash with this message.
    let sys = System::new_all().expect("Cannot read system info");
    vec![
        ("Procesador", cpu(&sys)),
        ("Gráfica", gpu()),
        ("RAM", ram(&sys)),
        ("Almacenamiento", storage()),
        ("Sistema operativo", os()),
    ]
}

fn system_score() -> f64 {
    let sys = System::new_all().expect("Cannot read system info");
    let cpu_score = (sys.cpus().len() as f64 / 16.0 * 10.0).min(10.0);
    let ram_score =
    (sys.total_memory() as f64 / (16.0 * (1u64 << 30) as f64) * 10.0).min(10.0);
    let gpu_name = gpu().to_lowercase();
    let gpu_score = if gpu_name.contains("desconocida") {
        5.0
    } else if gpu_name.contains("[discrete]") {
        9.0
    } else {
        6.0
    };
    let storage_name = storage().to_lowercase();
    let storage_score = if storage_name.contains("ssd") {
        9.0
    } else if storage_name.contains("hdd") {
        4.0
    } else {
        5.0
    };
    (cpu_score + ram_score + gpu_score + storage_score) / 4.0
}



fn cpu(sys: &System) -> String {
    // `let ... else` = unwrap or bail out early.
    let Some(c) = sys.cpus().first() else { return "Desconocido".into() };
    // Intel/AMD already put the model in the brand text. P+E core split is not exposed by any OS API in a simple way, so we show physical cores / threads instead.
    let cores = System::physical_core_count()
    .map(|p| format!(" ({p}C/{}T)", sys.cpus().len()))
    .unwrap_or_default();
    // Frequency = current clock in MHz (can be 0 on some systems, then we hide it).
    let ghz = match c.frequency() {
        0 => String::new(),
        mhz => format!(" @ {:.2} GHz", mhz as f64 / 1000.0),
    };
    format!("{}{cores}{ghz}", c.brand().trim())
}

fn gpu() -> String {
    // sysinfo has no GPU info, so we ask each OS tool. `cfg!` = compile-time true/false.
    let raw = if cfg!(target_os = "windows") {
        run("powershell", &["-NoProfile", "-Command", "(Get-CimInstance Win32_VideoController).Name"])
    } else if cfg!(target_os = "macos") {
        run("sh", &["-c", "system_profiler SPDisplaysDataType | grep 'Chipset Model' | head -1 | cut -d: -f2"])
    } else {
        run("sh", &["-c", "lspci | grep -iE 'vga|3d' | head -1 | sed 's/.*: //; s/ (rev.*//'"])
    };
    let Some(raw) = raw else { return "Desconocida".into() };
    // Several GPUs (laptop / iGPU + dGPU)? Prefer one that is not Intel / Microsoft's basic driver.
    let name = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.contains("Intel") && !l.contains("Microsoft"))
        .unwrap_or_else(|| raw.lines().next().unwrap_or("").trim());
    // Guess only: names like "UHD" / "Iris" / "Apple" / "Graphics" are usually integrated.
    let kind = if ["UHD", "Iris", "Apple", "Graphics", "Vega"].iter().any(|k| name.contains(k)) {
        "Integrated"
    } else {
        "Discrete"
    };
    format!("{name} [{kind}]")
}

fn ram(sys: &System) -> String {
    let gb = ((sys.total_memory() as f64 / (1u64 << 30) as f64).ceil() as u64).next_multiple_of(4);
    let detail = ram_detail().map(|d| format!(" {d}")).unwrap_or_default();
    format!("{gb}GB RAM{detail}")
}

fn ram_detail() -> Option<String> {
    if !cfg!(target_os = "windows") {
        return None;
    }
    let out = run(
        "powershell",
        &["-NoProfile", "-Command", "$m=Get-CimInstance Win32_PhysicalMemory|select -first 1; $m.SMBIOSMemoryType; $m.ConfiguredClockSpeed"],
    )?; // `?` = return none
    let mut lines = out.lines();
    let ddr = match lines.next()?.trim() {
        "34" => "DDR5",
        "26" => "DDR4",
        "24" => "DDR3",
        _ => "",
    };
    let mhz = lines.next()?.trim();
    Some(format!("{ddr} {mhz} MHz").trim().to_string())
}

fn storage() -> String {
    let Ok(disks) = Disks::new_with_refreshed_list() else { return "Desconocido".into() };
    let mut seen = HashSet::new();
    let list: Vec<String> = disks
    .iter()
        // Skip USB sticks and tiny system partitions (boot, EFI, tmpfs...).
        .filter(|d| !d.is_removable() && d.total_space() > 20_000_000_000)
        // `insert` returns false if already there: same device mounted twice is skipped.
        .filter(|d| seen.insert((d.name().to_owned(), d.total_space())))
        .map(|d| {
            let gb = d.total_space() as f64 / 1e9;
            let size = if gb >= 900.0 { format!("{}TB", (gb / 1000.0).round()) } else { format!("{}GB", gb.round()) };
            match d.kind() {
                DiskKind::SSD => format!("{size} SSD"),
                DiskKind::HDD => format!("{size} HDD"),
                _ => size,
            }
        })
        .collect();
    if list.is_empty() { "Desconocido".into() } else { list.join(" + ") }
}

fn os() -> String {
    System::long_os_version()
    .ok()
    .or_else(|| System::name().ok())
    .unwrap_or_else(|| "Desconocido".into())
}

// Run the program, return its trimmed output, or None if it failed or printed nothing.
fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}
