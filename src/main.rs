// No console window: the app lives in the notification area.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod auth;
mod certs;
mod clipboard;
mod crash;
mod display;
mod files;
mod game;
mod gate;
mod icons;
mod input;
mod logfile;
mod pad;
mod perf;
mod rate;
mod rtc;
mod server;
mod stats;
mod tray;
mod video;

use std::{
    error::Error,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
    thread,
    time::Duration,
};

use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use qrcode::{render::svg, QrCode};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE},
        System::Threading::CreateMutexW,
        UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
    },
};

const HTTPS_PORT: u16 = 8443;

struct Options {
    ip: Option<Ipv4Addr>,
    data: PathBuf,
    dev: bool,
    /// Start without opening the window (autostart, restart).
    background: bool,
    restarted: bool,
    port: u16,
}

fn options() -> Result<Options, Box<dyn Error>> {
    let data = std::env::var_os("T2REMOTE_DATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("T2Remote"))
        })
        .ok_or("LOCALAPPDATA is not set")?;
    let mut o = Options {
        ip: None,
        data,
        dev: false,
        background: false,
        restarted: false,
        port: HTTPS_PORT,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ip" => o.ip = Some(args.next().ok_or("--ip needs an address")?.parse()?),
            "--dev" => o.dev = true,
            "--background" => o.background = true,
            "--restarted" => o.restarted = true,
            "--port" => o.port = args.next().ok_or("--port needs a number")?.parse()?,
            _ => {
                return Err(format!(
                    "unknown option {arg} (--ip ADDR, --port N, --background, --dev)"
                )
                .into())
            }
        }
    }
    Ok(o)
}

/// The address of the adapter that has the default route. No packet is sent.
fn lan_ip() -> Result<Ipv4Addr, Box<dyn Error>> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect("192.0.2.1:9")?;
    match socket.local_addr()?.ip() {
        IpAddr::V4(ip) => Ok(ip),
        IpAddr::V6(_) => Err("no IPv4 address; pass --ip".into()),
    }
}

/// Holds a named mutex while running. `None` means a copy is already running.
fn single_instance(port: u16, wait: bool) -> Option<HANDLE> {
    let name = tray::wide(&format!("Local\\T2Remote-{port}"));
    // After "restart" the old process needs a moment to exit.
    for _ in 0..if wait { 100 } else { 1 } {
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return Some(handle);
            }
            let _ = CloseHandle(handle);
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Secret for the PC page, kept in this account's data folder.
fn local_key(data: &std::path::Path) -> Result<String, Box<dyn Error>> {
    let file = data.join("pc.key");
    if let Ok(key) = std::fs::read_to_string(&file) {
        if key.len() == 64 {
            return Ok(key);
        }
    }
    let mut bytes = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| "system random source")?;
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&file, &key)?;
    Ok(key)
}

fn run() -> Result<(), Box<dyn Error>> {
    env_logger::init();
    let options = options()?;
    unsafe {
        // Without this, Windows scales coordinates and clicks land off target.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // Certificate guide and PC page sit 37 and 38 ports above the app.
    let https_port = options.port;
    let setup_port = https_port.checked_add(37).ok_or("port too high")?;
    let local_port = https_port.checked_add(38).ok_or("port too high")?;
    std::fs::create_dir_all(&options.data)?;
    let key = local_key(&options.data)?;
    // The secret travels in the fragment, which the browser never sends.
    let local_url = format!(
        "http://127.0.0.1:{local_port}/{}#k={key}",
        if options.dev { "pc" } else { "" }
    );
    let Some(_instance) = single_instance(https_port, options.restarted) else {
        // Double-clicking the icon again just shows the window.
        tray::open_window(&local_url);
        return Ok(());
    };

    logfile::open(&options.data);
    crash::install();
    perf::process();
    // ring keeps the build free of CMake and NASM; aws-lc-rs would need both.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    provider
        .install_default()
        .map_err(|_| "TLS provider already installed")?;

    let ip = match options.ip {
        Some(ip) => ip,
        None => {
            // Right after sign-in the network may not be up yet.
            let mut tries = if options.background { 60 } else { 1 };
            loop {
                match lan_ip() {
                    Ok(ip) => break ip,
                    Err(_) if tries > 1 => {
                        tries -= 1;
                        thread::sleep(Duration::from_secs(1));
                    }
                    Err(e) => return Err(format!("네트워크에 연결되어 있지 않아요 ({e})").into()),
                }
            }
        }
    };
    let shared = ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64;
    if !(ip.is_private() || ip.is_loopback() || shared) {
        return Err(format!("{ip} 는 내부 IP가 아니에요. T2Remote는 내부망 전용입니다.").into());
    }
    let certs = certs::load_or_create(&options.data, ip)?;
    // A crash must not leave the virtual monitor on the desktop.
    display::reset();
    display::tidy_forever();

    let app_url = format!("https://{ip}:{https_port}/");
    let plain_host = format!("{ip}:{setup_port}");
    let setup_url = format!("http://{plain_host}/");
    let code = QrCode::new(setup_url.as_bytes()).map_err(|e| format!("QR code: {e:?}"))?;
    let qr_svg = code
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .dark_color(svg::Color("#0b0b0c"))
        .light_color(svg::Color("#ffffff"))
        .build();

    let app = Arc::new(server::App {
        auth: auth::Auth::load(options.data.join("devices.txt")),
        hub: video::Hub::start(),
        sound: audio::Sound::start(),
        files: files::Files::load(
            &options.data,
            std::env::var_os("USERPROFILE").map(PathBuf::from),
            tray::downloads(),
        ),        ip,
        plain_host,
        ca_der: certs.ca_der,
        ca_fingerprint: certs.ca_fingerprint,
        app_url: app_url.clone(),
        setup_url,
        qr_svg,
        generation: tokio::sync::watch::channel(0).0,
        device: std::sync::Mutex::new(String::new()),
        local_key: key,
        connected: AtomicU64::new(0),
    });

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let tls = RustlsConfig::from_pem(
            certs.leaf_pem.into_bytes(),
            certs.leaf_key_pem.into_bytes(),
        )
        .await?;
        // Bind everything before announcing, so a busy port fails loudly.
        let busy = |port: u16, e: std::io::Error| {
            format!(
                "{port} 포트를 열 수 없어요. 터미널에서 켜 둔 T2Remote가 있으면 먼저 끄세요.\n\n{e}"
            )
        };
        let setup = tokio::net::TcpListener::bind((ip, setup_port))
            .await
            .map_err(|e| busy(setup_port, e))?;
        let local = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, local_port))
            .await
            .map_err(|e| busy(local_port, e))?;
        let secure = std::net::TcpListener::bind(SocketAddr::from((ip, https_port)))
            .map_err(|e| busy(https_port, e))?;
        secure.set_nonblocking(true)?;
        // HTTP/1.1 only: nothing here needs HTTP/2, and it is one thing fewer
        // for a mobile browser to disagree about.
        let mut config = (*tls.get_inner()).clone();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = RustlsAcceptor::new(RustlsConfig::from_config(Arc::new(config)));
        let https = axum_server::from_tcp(secure)?
            .acceptor(gate::Gate::new(acceptor, format!("{ip}:{https_port}")))
            .serve(server::secure(app.clone()).into_make_service());
        let setup = axum::serve(setup, server::plain(app.clone()));
        let local = axum::serve(local, server::local(app.clone(), local_port, options.dev));
        tokio::spawn(async move {
            let result = tokio::select! {
                r = https => r,
                r = setup => r,
                r = local => r,
            };
            logfile::line(&format!("server stopped: {result:?}"));
            tray::post(tray::Action::Quit);
        });
        Ok::<_, Box<dyn Error>>(())
    })?;

    logfile::line(&format!(
        "T2Remote running at {} and {app_url} (PC page on port {local_port})",
        app.setup_url
    ));
    // The QR/PIN window only opens by itself until a first tablet is paired;
    // after that, clicking the tray icon (or starting again) shows it.
    let first_run = !app.auth.has_devices();
    if first_run && !options.background {
        tray::open_window(&local_url);
    }
    let announce = !first_run && !options.background;
    // Options that "restart" should keep.
    let mut args = Vec::new();
    if let Some(ip) = options.ip {
        args.extend(["--ip".to_string(), ip.to_string()]);
    }
    args.extend(["--port".to_string(), https_port.to_string()]);
    if options.dev {
        args.push("--dev".into());
    }
    tray::run(app, local_url, args, announce)?;
    pad::quit();
    display::reset();
    runtime.shutdown_background();
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        logfile::line(&format!("error: {e}"));
        tray::error_box(&e.to_string());
        std::process::exit(1);
    }
}
