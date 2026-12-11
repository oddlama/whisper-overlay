use color_eyre::eyre::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use futures_util::StreamExt;
use gdk::glib::ExitCode;
use gdk_wayland::{prelude::*, WaylandSurface};
use gtk::cairo::{RectangleInt, Region};
use gtk::gdk::Display;
use gtk::{glib, Application, ApplicationWindow, Label};
use gtk::{prelude::*, CssProvider};
use gtk_layer_shell::{Layer, LayerShell};
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::codec::LengthDelimitedCodec;

use crate::cli::{Command, ConnectionOpts};
use crate::hotkeys::HotkeyEvent;
use crate::keyboard::{apply_local_dictation_repairs, spawn_virtual_keyboard};
use crate::runtime;
use crate::util::{recv_message, send_audio_data, send_message};

const APP_ID: &str = "org.oddlama.whisper-overlay";

/// A grammar HUD line is shown only while its dictation session is still current.
pub(crate) fn status_message_current(finding_session: u64, current_session: u64) -> bool {
    finding_session == current_session
}

/// Live ASR paint is skipped once the session result is in flight or refined text is showing.
pub(crate) fn should_apply_live_model_result_to_hud(
    refined_hud_active: bool,
    typing_pending: bool,
    kind: &str,
) -> bool {
    if kind == "result" {
        return false;
    }
    !refined_hud_active && !typing_pending
}

/// Keep refine-and-type HUD updates tied to the session that queued typing, even if reconnect bumped `session_id`.
pub(crate) fn refined_hud_session_accepted(
    offered_session: u64,
    current_session: u64,
    typing_session_id: Option<u64>,
) -> bool {
    offered_session == current_session || typing_session_id == Some(offered_session)
}

/// Grammar findings must not replace the caption on `live_text` while refine or final HUD is active.
pub(crate) fn status_message_on_live_text(
    refined_hud_active: bool,
    typing_pending: bool,
) -> bool {
    !refined_hud_active && !typing_pending
}

const LISTENING_CUE_MARKUP: &str =
    "<span foreground=\"#6b7280\" size=\"smaller\"> listening</span>";
const REFINING_CUE_MARKUP: &str =
    "<span foreground=\"#6b7280\" size=\"smaller\"><i> refining</i></span>";

fn dim_live_word_markup(markup: &str) -> String {
    if markup.is_empty() {
        return String::new();
    }
    format!("<span foreground=\"#9aa3af\">{markup}</span>")
}

fn hud_markup_with_local_dictation_fixes(markup: &str) -> String {
    let trimmed = markup.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let orig_words = extract_colored_words(trimmed);
    let plain = hud_plain_from_markup(trimmed);
    let corrected = apply_local_dictation_repairs(&plain);
    hud_markup_for_corrected(&corrected, &orig_words)
}

/// Held-key partials: committed history normal, in-flight tail dimmed; cue is markup-only (never typed).
pub(crate) fn hud_markup_for_listening(history_markup: &str, live_markup: &str) -> String {
    let history = hud_markup_with_local_dictation_fixes(history_markup);
    let live = hud_markup_with_local_dictation_fixes(live_markup);
    let mut out = String::new();
    if !history.is_empty() {
        out.push_str(&history);
    }
    if !live.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&dim_live_word_markup(&live));
    }
    if !history.is_empty() || !live.is_empty() {
        out.push_str(LISTENING_CUE_MARKUP);
    }
    out
}

/// `result` already carries every session segment. Prepending `line_history` repeats them.
pub(crate) fn hud_markup_for_result_preview(result_markup: &str) -> String {
    hud_markup_for_refining_preview("", result_markup)
}

/// After `result`, before Bonsai: dim preview with fast phrase/glossary fixes — not full `dictation_corrected_plain`.
pub(crate) fn hud_markup_for_refining_preview(history_markup: &str, session_markup: &str) -> String {
    let history = hud_markup_with_local_dictation_fixes(history_markup);
    let session = hud_markup_with_local_dictation_fixes(session_markup);
    let mut body = String::new();
    if !history.is_empty() {
        body.push_str(&history);
    }
    if !session.is_empty() {
        if !body.is_empty() {
            body.push(' ');
        }
        body.push_str(&dim_live_word_markup(&session));
    }
    if body.is_empty() {
        return REFINING_CUE_MARKUP.trim_start().to_string();
    }
    format!("{body}{REFINING_CUE_MARKUP}")
}

#[derive(Debug)]
pub enum UiAction {
    /// The second field is the id `offer_flushed_audio` returned for this
    /// flush. Only a `result` or `flush_done` carries it. Live transcripts do not.
    ModelResult(serde_json::Value, Option<u64>),
    Disconnected(Option<String>),
    Connecting,
    Connected,
    Locking,
    /// `Some(id)` only takes effect while that dictation session is still the
    /// current one, so a slow refine-and-type from a previous session cannot
    /// close the overlay of the one the user just started.
    HideWindow(Option<u64>),
    ShowWindow,
    /// Grammar finding for `session`. Dropped when that dictation is no longer current,
    /// so a late judge result does not replace the next transcript or raise the window.
    StatusMessage(u64, String),
    /// Final ASR plain (trimmed, pre-Bonsai) and corrected text shown while typing.
    Refined(u64, String, String),
}

#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub enum ConnectionState {
    Connected,
    Disconnected,
}

#[derive(Debug, Deserialize)]
pub struct Word {
    #[allow(unused)]
    begin: f32,
    #[allow(unused)]
    end: f32,
    word: String,
    probability: f32,
}

#[derive(Debug, Deserialize)]
pub struct Segment {
    words: Vec<Word>,
}

#[derive(Debug, Deserialize)]
pub struct ModelResult {
    kind: String,
    #[allow(unused)]
    text: String,
    segments: Vec<Segment>,
}

async fn connect_whisper(
    connection_opts: &ConnectionOpts,
) -> Result<(OwnedReadHalf, OwnedWriteHalf)> {
    println!("Connecting to {}", connection_opts.address);
    let (socket_read, mut socket_write) = TcpStream::connect(&connection_opts.address)
        .await?
        .into_split();
    println!("Connected to {}", connection_opts.address);

    send_message(&mut socket_write, json!({"mode": "stream"})).await?;
    Ok((socket_read, socket_write))
}

async fn set_disconnect_status(ui_sender: &mpsc::Sender<UiAction>, message: &serde_json::Value) {
    let text = if let Some(status) = message.get("status").and_then(|x| x.as_str()) {
        status.to_string()
    } else {
        message.to_string()
    };
    ui_sender
        .send(UiAction::Disconnected(Some(text)))
        .await
        .unwrap();
}

/// Drop every offer this connection has not handed to a terminal yet.
fn discard_offered(pending: &mut VecDeque<u64>) {
    while let Some(id) = pending.pop_front() {
        crate::lesson::discard_flushed_audio(id);
    }
}

async fn handle_connection(
    mut connection_receiver: watch::Receiver<ConnectionState>,
    ui_sender: mpsc::Sender<UiAction>,
    connection_opts: ConnectionOpts,
) {
    ui_sender.send(UiAction::Disconnected(None)).await.unwrap();

    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let bytes_2 = bytes.clone();
    let (audio_tx, mut audio_rx) = watch::channel(());
    let (audio_shutdown_tx, audio_shutdown_rx) = std::sync::mpsc::channel();
    let audio_active = Arc::new(Mutex::new(false));
    let audio_active_2 = audio_active.clone();

    let audio_thread = std::thread::spawn(move || {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .expect("No input device available");

        println!("Input device: {}", device.name().unwrap());

        let config = cpal::StreamConfig {
            channels: 1,
            sample_rate: cpal::SampleRate(16000),
            buffer_size: cpal::BufferSize::Default,
        };

        let err_fn = move |err| {
            eprintln!("an error occurred on the audio stream: {}", err);
        };

        let stream = device
            .build_input_stream(
                &config,
                move |data: &[i16], _: &_| {
                    if !*audio_active_2.lock().expect("Could not lock audio stop") {
                        // BUG: https://github.com/RustAudio/cpal/issues/771
                        return;
                    }
                    bytes_2
                        .lock()
                        .expect("Could not lock mutex to write audio data")
                        .extend_from_slice(bytemuck::cast_slice(data));
                    let _ = audio_tx.send(());
                },
                err_fn,
                None,
            )
            .expect("Failed to build audio input stream");

        stream.play().expect("Failed to start audio stream");
        let _ = audio_shutdown_rx.recv();
    });

    loop {
        {
            if connection_receiver.changed().await.is_err() {
                break;
            }

            // Wait until we should connect
            let desired_state = *connection_receiver.borrow_and_update();
            match desired_state {
                ConnectionState::Connected => {
                    ui_sender.send(UiAction::ShowWindow).await.unwrap();
                }
                ConnectionState::Disconnected => {
                    ui_sender.send(UiAction::HideWindow(None)).await.unwrap();
                    continue;
                }
            }

            ui_sender.send(UiAction::Connecting).await.unwrap();
            let (mut socket_read, mut socket_write) = match connect_whisper(&connection_opts).await
            {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Failed to connect to {}: {}", connection_opts.address, e);
                    ui_sender
                        .send(UiAction::Disconnected(Some(e.to_string())))
                        .await
                        .unwrap();
                    continue;
                }
            };

            match recv_message(&mut socket_read).await {
                Ok(message) => {
                    if message.get("status") != Some(&json!("waiting for lock")) {
                        eprintln!("error: received unexpected message: {}", message);
                        set_disconnect_status(&ui_sender, &message).await;
                        continue;
                    }
                }
                Err(e) => {
                    eprintln!("could not receive message from socket: {}", e);
                    ui_sender
                        .send(UiAction::Disconnected(Some(e.to_string())))
                        .await
                        .unwrap();
                    continue;
                }
            }

            ui_sender.send(UiAction::Locking).await.unwrap();

            match recv_message(&mut socket_read).await {
                Ok(message) => {
                    if message.get("status") != Some(&json!("lock acquired")) {
                        eprintln!("error: received unexpected message: {}", message);
                        set_disconnect_status(&ui_sender, &message).await;
                        continue;
                    }
                }
                Err(e) => {
                    eprintln!("could not receive message from socket: {}", e);
                    ui_sender
                        .send(UiAction::Disconnected(Some(e.to_string())))
                        .await
                        .unwrap();
                    continue;
                }
            }

            ui_sender.send(UiAction::Connected).await.unwrap();

            let (shutdown_tx, mut shutdown_rx) = watch::channel(());
            // Start audio thread
            *audio_active.lock().expect("Could not lock audio stop") = true;

            let mut utterance = Vec::<u8>::new();
            let mut capture_audio = true;
            // Ids this connection offered, in flush order. A terminal may take
            // only the id from its own offer. A break drops whatever is left.
            let mut pending_offers: VecDeque<u64> = VecDeque::new();
            let mut shutdown_timer: Option<JoinHandle<()>> = None;
            let mut read_message_frame = LengthDelimitedCodec::builder()
                .length_field_offset(0) // default value
                .length_field_length(4)
                .length_adjustment(0) // default value
                .num_skip(4) // skip the first 4 bytes
                .new_read(socket_read);

            loop {
                tokio::select! {
                    message = read_message_frame.next() => {
                        let Some(message) = message else {
                            continue;
                        };

                        let message: Result<serde_json::Value> = message.wrap_err("Failed to read next message")
                            .and_then(|x| String::from_utf8(x.to_vec()).wrap_err("Failed to convert message to utf8"))
                            .and_then(|x| serde_json::from_str(&x).wrap_err("Failed to parse json"));

                        match message {
                            Ok(message) => {
                                if message.get("segments").is_some() {
                                    // Local patch: upstream compared with != here, so a final
                                    // "result" never cancelled the shutdown timer and every
                                    // stop waited out the full flush timeout. Shut down as
                                    // soon as the server sends the final result, or confirms
                                    // there is none ("flush_done", local server patch).
                                    let kind = message.get("kind");
                                    let terminal = kind == Some(&json!("result"))
                                        || kind == Some(&json!("flush_done"));
                                    // Pair this terminal with the offer from the same flush.
                                    // Live transcripts do not take a clip.
                                    let offered_id = if terminal {
                                        pending_offers.pop_front()
                                    } else {
                                        None
                                    };
                                    if terminal {
                                        // If this is a result message, and we have a running shutdown timer
                                        // (i.e. we want to disconnect), we use this as the final result.
                                        if let Some(ref timer) = shutdown_timer {
                                            timer.abort();
                                            shutdown_timer = None;
                                            let _ = shutdown_tx.send(());
                                            println!("Received final result for this session in time, signalling shutdown");
                                        }
                                    }
                                    ui_sender
                                        .send(UiAction::ModelResult(message, offered_id))
                                        .await
                                        .unwrap();
                                } else {
                                    eprintln!("ignoring unsolicited message: {}", message.to_string());
                                }
                            },
                            Err(e) => {
                                eprintln!("could not receive message from socket: {:#}", e);
                                discard_offered(&mut pending_offers);
                                ui_sender
                                    .send(UiAction::Disconnected(Some(e.to_string())))
                                    .await
                                    .unwrap();
                                break;
                            },
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        println!("Ready to disconnect.");
                        // Processing is finished. A flush that never got a terminal
                        // still holds its offer id; drop that clip before leaving.
                        shutdown_rx.mark_unchanged(); // Mark state seen
                        discard_offered(&mut pending_offers);
                        ui_sender.send(UiAction::Disconnected(None)).await.unwrap();
                        break;
                    }
                    _ = audio_rx.changed() => {
                        audio_rx.mark_unchanged(); // Mark state seen
                        let data = std::mem::take(&mut *bytes.lock().expect("Could not lock mutex to read audio data"));
                        if capture_audio {
                            crate::lesson::snapshot_pcm(&data, &mut utterance);
                        }

                        if let Err(e) = send_audio_data(&mut socket_write, &data).await {
                            eprintln!("could not write audio data to socket: {}", e);
                            discard_offered(&mut pending_offers);
                            ui_sender
                                .send(UiAction::Disconnected(Some(e.to_string())))
                                .await
                                .unwrap();
                            break;
                        }
                    }
                    _ = connection_receiver.changed() => {
                        // Wait until we should disconnect
                        if *connection_receiver.borrow_and_update() == ConnectionState::Disconnected {
                            println!("Done, notifying server to finish...");
                            // Pause audio thread
                            *audio_active.lock().expect("Could not lock audio stop") = false;
                            if capture_audio {
                                let residual = {
                                    let mut pending = bytes
                                        .lock()
                                        .expect("Could not lock mutex to copy audio data");
                                    crate::lesson::take_residual(&mut pending, &mut utterance)
                                };
                                capture_audio = false;
                                let offered_id = crate::lesson::offer_flushed_audio(std::mem::take(
                                    &mut utterance,
                                ));
                                pending_offers.push_back(offered_id);
                                if let Err(e) = send_audio_data(&mut socket_write, &residual).await {
                                    eprintln!("could not write audio data to socket: {}", e);
                                    discard_offered(&mut pending_offers);
                                    ui_sender
                                        .send(UiAction::Disconnected(Some(e.to_string())))
                                        .await
                                        .unwrap();
                                    break;
                                }
                            }

                            // Don't disconnect immediately, instead instruct the server to flush
                            if let Err(e) = send_message(&mut socket_write, json!({"action": "flush"})).await {
                                eprintln!("could not send flush action to socket: {}", e);
                                discard_offered(&mut pending_offers);
                                ui_sender
                                    .send(UiAction::Disconnected(Some(e.to_string())))
                                    .await
                                    .unwrap();
                                break;
                            }

                            // If the server fails to respond within a short timeframe, we will force-kill.
                            let shutdown_tx_2 = shutdown_tx.clone();
                            let timer = runtime().spawn(async move {
                                tokio::time::sleep(Duration::from_millis(4000)).await;
                                println!("Server has not responded to flush, forcing disconnect now.");
                                let _ = shutdown_tx_2.send(());
                            });
                            shutdown_timer = Some(timer);
                        } else {
                            // If the client wants to reconnect, cancel any running disconnect timers
                            if let Some(ref timer) = shutdown_timer {
                                timer.abort();
                                shutdown_timer = None;
                            }
                            // Restart audio thread
                            *audio_active.lock().expect("Could not lock audio stop") = true;
                            capture_audio = true;
                            println!("Staying connected due to user request...");
                        }
                    }
                };
            }

            discard_offered(&mut pending_offers);
            println!("Disconnecting.");
        }

        // Window remains open while spawn_virtual_keyboard refines text with Bonsai LLM
        // and types via ydotool. Keyboard handler sends UiAction::HideWindow when done.
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(150)) => {},
            _ = connection_receiver.changed() => {
                connection_receiver.mark_changed();
                // Early break so the request can be prioritized
            }
        };

        println!("Waiting for next connection request");
    }

    // Stop and join audio thread
    let _ = audio_shutdown_tx.send(());
    audio_thread.join().expect("Could not join audio_thread");
}

async fn handle_hotkey(
    mut hotkey_receiver: mpsc::Receiver<HotkeyEvent>,
    connection_sender: watch::Sender<ConnectionState>,
) {
    while let Some(event) = hotkey_receiver.recv().await {
        match event {
            HotkeyEvent::Pressed => {
                let _ = connection_sender.send(ConnectionState::Connected);
                // window will be hidden as soon as connection task is ready
            }
            HotkeyEvent::Released => {
                let _ = connection_sender.send(ConnectionState::Disconnected);
                // window will be hidden as soon as transcription task is finished
            }
        }
    }
}

const DEFAULT_CONFIDENCE_RAMP: [&str; 5] =
    ["#e60000", "#e67300", "#e5e600", "#73e600", "#00e600"];

fn load_confidence_ramp() -> Vec<String> {
    let path = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
        })
        .join("whisper-overlay")
        .join("gradient.txt");

    let stops: Vec<String> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .split_whitespace()
        .map(|s| s.to_string())
        .filter(|s| s.starts_with('#'))
        .collect();

    if stops.len() >= 2 {
        stops
    } else {
        DEFAULT_CONFIDENCE_RAMP.iter().map(|s| s.to_string()).collect()
    }
}

pub fn launch_app(opts: Command) -> Result<()> {
    // Create a new application
    let app = Application::builder().application_id(APP_ID).build();

    let Command::Overlay { style, .. } = opts.clone() else {
        bail!("got invalid command options");
    };

    // Connect to signals
    app.connect_startup(move |_| load_css(style.clone()));
    app.connect_activate(move |app| build_ui(app, opts.clone()));

    // Run the application
    let exit_code = app.run_with_args::<&str>(&[]);
    if exit_code != ExitCode::SUCCESS {
        bail!("Could not launch gtk application: {:?}", exit_code);
    };

    Ok(())
}

fn load_css(style: Option<PathBuf>) {
    // Load the CSS file and add it to the provider
    let provider = CssProvider::new();
    if let Some(path) = style {
        provider.load_from_path(path);
    } else {
        provider.load_from_string(include_str!("style.css"));
    }

    // Add the provider to the default screen
    gtk::style_context_add_provider_for_display(
        &Display::default().expect("Could not connect to a display."),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn build_ui(app: &Application, opts: Command) {
    let Command::Overlay {
        connection_opts,
        hotkey,
        ..
    } = opts
    else {
        panic!("build_ui() got invalid command options");
    };

    let main_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .can_target(false)
        .can_focus(false)
        .focus_on_click(false)
        .build();
    main_box.add_css_class("main-box");

    let live_text = Label::builder()
        .wrap(true)
        .wrap_mode(gdk::pango::WrapMode::WordChar)
        .justify(gtk::Justification::Left)
        .halign(gtk::Align::Start)
        .can_target(false)
        .can_focus(false)
        .focus_on_click(false)
        .visible(false)
        .max_width_chars(52)
        .build();
    live_text.add_css_class("live-text");
    // Do not add a per-frame tick that calls queue_draw(). While the HUD is
    // mapped that schedules a new frame forever and pegs a core (~99%). The
    // STT socket closes before refine-and-type hides the window, so
    // hud-stt-heal reads that as a wedge and restarts the overlay.
    // set_markup / the explicit queue_draw calls below already repaint.
    main_box.append(&live_text);

    let status_label = Label::builder()
        .halign(gtk::Align::Start)
        .can_target(false)
        .can_focus(false)
        .focus_on_click(false)
        .visible(false)
        .build();
    status_label.add_css_class("connection-status");
    main_box.append(&status_label);

    // Create a new window and present it
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Whisper Overlay")
        .decorated(false)
        .focus_on_click(false)
        .resizable(false)
        .can_target(false)
        .focusable(false)
        .default_height(0)
        .child(&main_box)
        .build();

    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(gtk_layer_shell::KeyboardMode::None);
    window.set_anchor(gtk_layer_shell::Edge::Bottom, true);
    window.set_margin(gtk_layer_shell::Edge::Bottom, 200);
    window.set_namespace("whisper-overlay");

    window.connect_realize(|window| {
        let wayland_surface = window.surface().and_downcast::<WaylandSurface>().unwrap();
        wayland_surface.set_input_region(&Region::create_rectangle(&RectangleInt::new(0, 0, 0, 0)));
        window.set_visible(false);
    });

    window.present();

    let (ui_sender, mut ui_receiver) = mpsc::channel(64);
    crate::lesson::register_status_ui(ui_sender.clone());
    let (connection_sender, connection_receiver) = watch::channel(ConnectionState::Disconnected);
    let (hotkey_sender, hotkey_receiver) = mpsc::channel(64);
    let (virtual_keyboard_sender, virtual_keyboard_receiver) = mpsc::channel(64);

    // Spawn connection manager
    runtime().spawn(
        glib::clone!(@strong connection_receiver, @strong ui_sender => async move {
            handle_connection(connection_receiver, ui_sender, connection_opts.clone()).await;
        }),
    );

    // Spawn hotkey detector
    runtime().spawn(glib::clone!(@strong hotkey_sender => async move {
        crate::hotkeys::register_and_watch(hotkey_sender, hotkey).await;
    }));

    // Spawn hotkey processor
    runtime().spawn(glib::clone!(@strong connection_sender => async move {
        handle_hotkey(hotkey_receiver, connection_sender).await;
    }));

    spawn_virtual_keyboard(virtual_keyboard_receiver, ui_sender.clone()).expect("Failed to spawn virutal keyboard");

    // Ui updater
    glib::spawn_future_local(async move {
        // Local patch: history used to expire after 6s, so a long dictation
        // scrolled away what had already been said. Keep every line of the
        // session instead and clear it when the next session connects.
        // Tracks whether text is on its way to the refine-and-type task. If a
        // session ends without producing any (empty ASR result, flush_done),
        // nothing would ever send HideWindow and the overlay stayed on screen.
        let mut typing_pending = false;
        // Bumped for every dictation. Late messages from an earlier session
        // carry the id they were started with and are dropped.
        let mut session_id: u64 = 0;
        // (plain text, pango markup) per finalised utterance. The plain copy is
        // only there to measure the rolling window in characters.
        let mut line_history: Vec<(String, String)> = vec![];
        let mut refined_hud_active = false;
        // Session that most recently queued refine-and-type; stays valid after ShowWindow bumps `session_id`.
        let mut typing_session_id: Option<u64> = None;
        // How much of the running dictation stays on screen. Older utterances
        // drop off the front once the visible text passes this. Applies only to
        // the live transcript; the refined text shown after a session is never
        // truncated.
        const HISTORY_CHARS: usize = 750;

        // Word colours are picked from a low-to-high confidence ramp. The stops
        // come from ~/.config/whisper-overlay/gradient.txt when it exists, so
        // whisper-overlay-theme can re-tune them for whatever panel colour the
        // Noctalia bar is using; the built-in ramp assumes a dark panel.
        let ramp = load_confidence_ramp();
        let ramp_refs: Vec<&str> = ramp.iter().map(|s| s.as_str()).collect();
        let gradient = colorgrad::CustomGradient::new()
            .html_colors(&ramp_refs)
            .build()
            .expect("Could not build color gradient");

        while let Some(ui_action) = ui_receiver.recv().await {
            match ui_action {
                UiAction::ModelResult(value, offered_id) => {
                    // Only the id from this flush's offer. A dropped id claims nothing.
                    let utterance_id = offered_id.and_then(crate::lesson::claim_flushed_audio);
                    match serde_json::from_value::<ModelResult>(value) {
                        Ok(res) => {
                            let mut to_type = "".to_string();
                            let mut line_markup = "".to_string();
                            let mut line_plain = "".to_string();

                            for (si, segment) in res.segments.iter().enumerate() {
                                if si != 0 {
                                    line_markup += "\n";
                                    line_plain += " ";
                                }

                                for (wi, word) in segment.words.iter().enumerate() {
                                    let color = gradient.at(word.probability.into());
                                    let word = if wi == 0 {
                                        word.word.trim_start()
                                    } else {
                                        &word.word
                                    };

                                    to_type += &word;
                                    line_plain += word;
                                    line_markup += &format!(
                                        "<span color=\"{fg}\">{text}</span>",
                                        fg = color.to_hex_string(),
                                        text = glib::markup_escape_text(word)
                                    );
                                }

                                to_type = to_type.trim_end().to_string() + "\n";
                            }

                            // Local patch: the HUD shows the whole train of thought,
                            // not just the sentence in flight -- committed utterances
                            // in front, the live preview last, trimmed from the front
                            // to HISTORY_CHARS.
                            let mut visible = line_plain.chars().count();
                            let mut start = 0;
                            for (plain, _) in line_history.iter().rev() {
                                let len = plain.chars().count() + 1;
                                if visible + len > HISTORY_CHARS {
                                    break;
                                }
                                visible += len;
                                start += 1;
                            }
                            let keep = line_history.len() - start;

                            let paint_live = should_apply_live_model_result_to_hud(
                                refined_hud_active,
                                typing_pending,
                                &res.kind,
                            );
                            if paint_live {
                                let history_markup = line_history[keep..]
                                    .iter()
                                    .map(|(_, m)| m.as_str())
                                    .collect::<Vec<&str>>()
                                    .join(" ");
                                let listening = hud_markup_for_listening(&history_markup, &line_markup);
                                live_text.set_markup(&listening);
                                if !line_plain.trim().is_empty() {
                                    live_text.set_visible(true);
                                    // The transcript is the panel. Drop the
                                    // "connected" / lock line once words arrive.
                                    status_label.set_markup("");
                                    status_label.set_visible(false);
                                }
                            }

                            match res.kind.as_str() {
                                // A finalised utterance: commit it so the next live
                                // preview does not wipe it off the HUD.
                                "utterance" => {
                                    if paint_live && !line_plain.trim().is_empty() {
                                        line_history.push((line_plain, line_markup));
                                    }
                                }
                                // End of the session: the server sends every segment
                                // of it, so this is what gets refined and typed.
                                "result" => {
                                    if line_history.is_empty() && !line_plain.trim().is_empty() {
                                        line_history.push((line_plain.clone(), line_markup.clone()));
                                    }
                                    if !to_type.trim().is_empty() {
                                        typing_pending = true;
                                        typing_session_id = Some(session_id);
                                        let asr_plain = to_type.replace('\n', " ").trim().to_string();
                                        if !asr_plain.is_empty() {
                                            let preview = hud_markup_for_result_preview(&line_markup);
                                            live_text.set_markup(&preview);
                                            live_text.set_visible(true);
                                        }
                                        if virtual_keyboard_sender
                                            .send((session_id, utterance_id, to_type))
                                            .await
                                            .is_err()
                                        {
                                            if let Some(id) = utterance_id {
                                                crate::lesson::discard_flushed_audio(id);
                                            }
                                        }
                                    } else if let Some(id) = utterance_id {
                                        crate::lesson::discard_flushed_audio(id);
                                    }
                                }
                                "flush_done" => {
                                    if let Some(id) = utterance_id {
                                        crate::lesson::discard_flushed_audio(id);
                                    }
                                }
                                _ => {}
                            }
                        }
                        Err(e) => {
                            if let Some(id) = utterance_id {
                                crate::lesson::discard_flushed_audio(id);
                            }
                            eprintln!("error: ignoring invalid model result data: {e}");
                        }
                    }
                }
                UiAction::HideWindow(id) => {
                    if id.is_some_and(|id| {
                        !refined_hud_session_accepted(id, session_id, typing_session_id)
                    }) {
                        continue;
                    }
                    typing_pending = false;
                    refined_hud_active = false;
                    typing_session_id = None;
                    window.set_visible(false);
                    window.queue_draw();
                    live_text.set_markup("");
                    live_text.set_visible(false);
                    status_label.set_markup("");
                    status_label.set_visible(false);
                }
                UiAction::ShowWindow => {
                    session_id = session_id.wrapping_add(1);
                    refined_hud_active = false;
                    // Just don't ask, this is not an oversight!
                    // If the window is not toggled, on, off, on, it won't show the first time.
                    // This is somehow related to hiding the window in connect_realize.
                    window.set_visible(true);
                    window.set_visible(false);
                    window.set_visible(true);
                    window.queue_draw();
                    status_label.queue_draw();
                }
                UiAction::Disconnected(reason) => {
                    if !typing_pending {
                        // Nothing to type: dismiss the overlay here, since the
                        // typing task will never send HideWindow.
                        window.set_visible(false);
                        window.queue_draw();
                        live_text.set_markup("");
                        live_text.set_visible(false);
                        status_label.set_markup("");
                        status_label.set_visible(false);
                    } else if let Some(reason) = reason {
                        status_label.set_markup(&format!(
                            "<span color='gray'>{}</span>",
                            glib::markup_escape_text(&reason)
                        ));
                        status_label.set_visible(true);
                        status_label.queue_draw();
                    }
                }
                UiAction::Connecting => {
                    status_label.set_markup("<span color='yellow'></span> Connecting");
                    status_label.set_visible(true);
                    status_label.queue_draw();
                }
                UiAction::Locking => {
                    status_label.set_markup("<span color='orange'></span> Waiting for model lock");
                    status_label.set_visible(true);
                    status_label.queue_draw();
                }
                UiAction::Connected => {
                    line_history.clear();
                    refined_hud_active = false;
                    typing_session_id = None;
                    live_text.set_markup("");
                    live_text.set_visible(false);
                }
                UiAction::StatusMessage(id, msg) => {
                    if !status_message_current(id, session_id) {
                        continue;
                    }
                    let msg = glib::markup_escape_text(&msg);
                    window.set_visible(true);
                    if status_message_on_live_text(refined_hud_active, typing_pending) {
                        live_text.set_markup(&format!("<span color='#4ab0fa'><b>{msg}</b></span>"));
                        live_text.set_visible(true);
                        status_label.set_markup("");
                        status_label.set_visible(false);
                    } else {
                        status_label.set_markup(&format!("<span color='#4ab0fa'><b>{msg}</b></span>"));
                        status_label.set_visible(true);
                    }
                }
                UiAction::Refined(id, asr_plain, corrected) => {
                    if !refined_hud_session_accepted(id, session_id, typing_session_id) {
                        continue;
                    }
                    let raw_markup = line_history
                        .iter()
                        .map(|(_, m)| m.as_str())
                        .collect::<Vec<&str>>()
                        .join(" ");

                    let mut orig_words = extract_colored_words(&raw_markup);
                    let asr_words = asr_plain.split_whitespace().count();
                    if asr_words > 0 && orig_words.len() > asr_words {
                        orig_words = orig_words.split_off(orig_words.len() - asr_words);
                    }
                    let refined_markup = hud_markup_for_corrected(&corrected, &orig_words);
                    live_text.set_markup(&refined_markup);
                    live_text.queue_draw();
                    line_history.clear();
                    line_history.push((corrected.clone(), refined_markup.clone()));
                    refined_hud_active = true;
                    let _ = asr_plain;
                    if !corrected.trim().is_empty() {
                        live_text.set_visible(true);
                    }

                    status_label.set_markup("");
                    status_label.set_visible(false);
                }
            }
        }
    });
}

#[derive(Debug, Clone)]
struct ColoredWord {
    text: String,
    color: String,
}

fn extract_colored_words(markup: &str) -> Vec<ColoredWord> {
    let mut words = Vec::new();
    let mut rest = markup;
    while let Some(start_idx) = rest.find("<span color=\"") {
        let tag_start = start_idx + "<span color=\"".len();
        rest = &rest[tag_start..];
        if let Some(color_end) = rest.find("\">") {
            let color = &rest[..color_end];
            rest = &rest[color_end + 2..];
            if let Some(text_end) = rest.find("</span>") {
                let text = &rest[..text_end];
                words.push(ColoredWord {
                    text: text.to_string(),
                    color: color.to_string(),
                });
                rest = &rest[text_end + "</span>".len()..];
            } else {
                break;
            }
        } else {
            break;
        }
    }
    words
}

fn unescape_markup_text(text: &str) -> String {
    text.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn hud_plain_from_markup(markup: &str) -> String {
    extract_colored_words(markup)
        .into_iter()
        .map(|w| unescape_markup_text(&w.text))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Confidence colors from ASR, but visible words always come from `corrected`.
fn hud_markup_for_corrected(corrected: &str, original_words: &[ColoredWord]) -> String {
    let default_color = "#e3e6eb";
    let refined_tokens: Vec<&str> = corrected.split_whitespace().collect();
    let orig_count = original_words.len();
    refined_tokens
        .iter()
        .enumerate()
        .map(|(i, token)| {
            let pos = (i * orig_count.max(1)) / refined_tokens.len().max(1);
            let color = if pos < orig_count {
                &original_words[pos].color
            } else {
                default_color
            };
            format!(
                "<span color=\"{color}\">{}</span>",
                glib::markup_escape_text(token)
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod markup_unescape_tests {
    use super::{hud_markup_for_corrected, hud_plain_from_markup, unescape_markup_text, ColoredWord};

    #[test]
    fn hud_plain_unescapes_apostrophe_entities() {
        assert_eq!(unescape_markup_text("That&apos;s"), "That's");
    }

    #[test]
    fn corrected_glyphs_used_not_asr_eos_spans() {
        let corrected =
            "That's the exported tax, but in the graphical amateur interface the the HUD that I can see EOUS design and spelled EOUS.";
        let orig_words: Vec<ColoredWord> = "That's EOS design spelled EOS"
            .split_whitespace()
            .map(|w| ColoredWord {
                text: w.to_string(),
                color: "#ff8800".to_string(),
            })
            .collect();
        let hud = hud_markup_for_corrected(corrected, &orig_words);
        assert_eq!(hud_plain_from_markup(&hud), corrected);
        assert!(!hud.contains(">EOS<"));
    }
}

fn format_refined_markup(refined_text: &str, original_words: &[ColoredWord]) -> String {
    if original_words.is_empty() {
        let escaped = glib::markup_escape_text(refined_text);
        return format!("<span color='#e3e6eb'>{escaped}</span>");
    }

    let default_color = "#e3e6eb";
    let refined_tokens: Vec<&str> = refined_text.split_whitespace().collect();
    let mut markup_parts = Vec::new();
    let orig_count = original_words.len();

    for (i, token) in refined_tokens.iter().enumerate() {
        let clean_token = token
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();

        let mut chosen_color: Option<&str> = None;
        if !clean_token.is_empty() && orig_count > 0 {
            let approx_idx = (i * orig_count) / refined_tokens.len().max(1);
            for delta in 0..orig_count {
                if approx_idx + delta < orig_count {
                    let orig_clean = original_words[approx_idx + delta]
                        .text
                        .trim_matches(|c: char| !c.is_alphanumeric())
                        .to_lowercase();
                    if orig_clean == clean_token {
                        chosen_color = Some(&original_words[approx_idx + delta].color);
                        break;
                    }
                }
                if delta <= approx_idx && (approx_idx - delta) < orig_count {
                    let orig_clean = original_words[approx_idx - delta]
                        .text
                        .trim_matches(|c: char| !c.is_alphanumeric())
                        .to_lowercase();
                    if orig_clean == clean_token {
                        chosen_color = Some(&original_words[approx_idx - delta].color);
                        break;
                    }
                }
            }
        }

        let color = chosen_color.unwrap_or_else(|| {
            let pos = (i * orig_count) / refined_tokens.len().max(1);
            if pos < orig_count {
                &original_words[pos].color
            } else if let Some(last) = original_words.last() {
                &last.color
            } else {
                default_color
            }
        });

        let escaped_token = glib::markup_escape_text(token);
        markup_parts.push(format!("<span color=\"{color}\">{escaped_token}</span>"));
    }

    markup_parts.join(" ")
}

#[cfg(test)]
fn levenshtein_distance(a: &[char], b: &[char]) -> usize {
    let mut costs: Vec<usize> = (0..=b.len()).collect();
    for (i, &ca) in a.iter().enumerate() {
        let mut last_val = i + 1;
        let mut prev_diag = i;
        for (j, &cb) in b.iter().enumerate() {
            let old_cost = costs[j + 1];
            let cost = if ca == cb { 0 } else { 1 };
            costs[j + 1] = (costs[j + 1] + 1)
                .min(last_val + 1)
                .min(prev_diag + cost);
            prev_diag = old_cost;
            last_val = costs[j + 1];
        }
    }
    costs[b.len()]
}

#[cfg(test)]
fn string_difference_ratio(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = a.trim().chars().collect();
    let b_chars: Vec<char> = b.trim().chars().collect();
    if a_chars.is_empty() && b_chars.is_empty() {
        return 0.0;
    }
    let max_len = std::cmp::max(a_chars.len(), b_chars.len());
    if max_len == 0 {
        return 0.0;
    }
    let distance = levenshtein_distance(&a_chars, &b_chars);
    distance as f64 / max_len as f64
}

#[cfg(test)]
mod tests {
    use crate::keyboard::{dictation_corrected_plain, dictation_payload_for_test, polish_after_refine};

    use super::{
        extract_colored_words, format_refined_markup, hud_markup_for_corrected,
        hud_markup_for_listening, hud_markup_for_refining_preview, hud_markup_for_result_preview,
        hud_plain_from_markup,
        refined_hud_session_accepted, should_apply_live_model_result_to_hud,
        status_message_current, status_message_on_live_text, string_difference_ratio, ColoredWord,
    };

    #[test]
    fn refined_hud_accepts_typing_session_after_reconnect_bump() {
        assert!(refined_hud_session_accepted(4, 5, Some(4)));
        assert!(!refined_hud_session_accepted(3, 5, Some(4)));
    }

    #[test]
    fn live_hud_ignores_late_partial_after_refined() {
        assert!(!should_apply_live_model_result_to_hud(true, false, "utterance"));
        let corrected = "spelling out EOUS";
        let mut line_plain = corrected.to_string();
        let partial = "spelling out EOS";
        if should_apply_live_model_result_to_hud(true, false, "utterance") {
            line_plain = partial.to_string();
        }
        assert_eq!(line_plain, corrected);
    }

    #[test]
    fn live_hud_ignores_partial_while_refine_pending() {
        assert!(!should_apply_live_model_result_to_hud(false, true, "utterance"));
    }

    #[test]
    fn status_message_stays_off_live_text_while_refining_or_final() {
        assert!(!status_message_on_live_text(true, false));
        assert!(!status_message_on_live_text(false, true));
        assert!(status_message_on_live_text(false, false));
    }

    #[test]
    fn listening_caption_applies_phrase_and_glossary_not_in_payload() {
        use crate::keyboard::apply_local_dictation_repairs;

        let asr = "This is mutesting the pronunciation of EOUS design and Brock.";
        let expected = apply_local_dictation_repairs(asr);

        let mut markup = String::new();
        for word in asr.split_whitespace() {
            markup.push_str(&format!("<span color=\"#88ff88\">{word}</span> "));
        }
        let listening = hud_markup_for_listening("", markup.trim_end());
        let plain = hud_plain_from_markup(&listening);
        assert_eq!(plain, expected);
        assert!(plain.contains("EOUS design"));
        assert!(plain.contains("Grok"));
        assert!(plain.contains("me testing"));
        assert!(!plain.to_lowercase().contains("listening"));
        assert!(listening.contains("listening"));

        let refining = hud_markup_for_result_preview(markup.trim_end());
        let refine_plain = hud_plain_from_markup(&refining);
        assert_eq!(refine_plain, expected);
        assert!(!refine_plain.to_lowercase().contains("refining"));

        let payload = dictation_payload_for_test(&expected, false);
        assert_eq!(payload.trim(), expected);
        assert!(!payload.to_lowercase().contains("listening"));
        assert!(!payload.to_lowercase().contains("refining"));
    }

    #[test]
    fn listening_markup_differs_from_final_and_cue_not_in_payload() {
        let history = "<span color=\"#ff0000\">hello</span>";
        let live = "<span color=\"#00ff00\">world</span>";
        let listening = hud_markup_for_listening(history, live);
        assert!(listening.contains("listening"));
        assert!(listening.contains("foreground=\"#9aa3af\""));
        let plain = hud_plain_from_markup(&listening);
        assert_eq!(plain, "hello world");
        assert!(!plain.to_lowercase().contains("listening"));

        let final_corrected = "hello world";
        let orig: Vec<_> = "hello world"
            .split_whitespace()
            .map(|w| ColoredWord {
                text: w.to_string(),
                color: "#aabbcc".to_string(),
            })
            .collect();
        let final_hud = hud_markup_for_corrected(final_corrected, &orig);
        assert_eq!(hud_plain_from_markup(&final_hud), final_corrected);
        assert_ne!(listening, final_hud);
        let payload = dictation_payload_for_test(final_corrected, false);
        assert_eq!(payload.trim(), final_corrected);
        assert!(!payload.contains("listening"));
    }

    #[test]
    fn result_before_refine_preview_is_not_full_dictation_corrected_plain() {
        use crate::keyboard::apply_local_dictation_repairs;

        let asr = "say EOS design";
        let phrase_only = apply_local_dictation_repairs(&asr);
        assert_eq!(phrase_only, "say EOUS design");
        let session = "<span color=\"#aabbcc\">say</span> <span color=\"#aabbcc\">EOS</span> <span color=\"#aabbcc\">design</span>";
        let preview = hud_markup_for_result_preview(session);
        let doubled = hud_markup_for_refining_preview(session, session);
        assert_ne!(hud_plain_from_markup(&preview), hud_plain_from_markup(&doubled));
        assert!(preview.contains("refining"));
        let plain = hud_plain_from_markup(&preview);
        assert_eq!(plain, phrase_only);
        assert!(!plain.to_lowercase().contains("refining"));
        assert_ne!(plain, asr);

        let llm = polish_after_refine(asr, asr);
        let (corrected, _) = dictation_corrected_plain(&llm);
        assert_eq!(corrected, phrase_only);
        let orig: Vec<_> = asr
            .split_whitespace()
            .map(|w| ColoredWord {
                text: w.to_string(),
                color: "#aabbcc".to_string(),
            })
            .collect();
        let final_hud = hud_markup_for_corrected(&corrected, &orig);
        assert_eq!(hud_plain_from_markup(&final_hud), corrected);
        assert!(!final_hud.contains("refining"));
    }

    #[test]
    fn restart_eos_without_design_stays_eos() {
        use crate::keyboard::apply_eous_design_phrase;
        assert_eq!(apply_eous_design_phrase("restart EOS now"), "restart EOS now");
    }

    #[test]
    fn stale_status_finding_is_dropped() {
        assert!(
            !status_message_current(1, 2),
            "a finding from a session that is no longer current is dropped"
        );
        assert!(
            status_message_current(4, 4),
            "a finding for the current session is kept"
        );
    }

    #[test]
    fn small_refine_edit_still_updates_hud_markup() {
        let asr = "The quick brown fox jumps over the lazy dog and runs across the meadow before the sun sets on the horizon today.";
        let corrected = "The quick brown fox jumps over the lazy dog and runs across the meadow before the sun sets on the horizon tonight.";
        let ratio = string_difference_ratio(asr, corrected);
        assert!(
            ratio <= 0.05,
            "fixture should stay under the old skip threshold (got {ratio})"
        );
        let mut markup = String::new();
        for word in asr.split_whitespace() {
            markup.push_str(&format!("<span color=\"#aabbcc\">{word}</span> "));
        }
        let orig = extract_colored_words(markup.trim_end());
        let asr_words = asr.split_whitespace().count();
        let mut orig_words = orig;
        if asr_words > 0 && orig_words.len() > asr_words {
            orig_words = orig_words.split_off(orig_words.len() - asr_words);
        }
        let refined_markup = format_refined_markup(corrected, &orig_words);
        assert!(
            refined_markup.contains("tonight"),
            "HUD markup must show the refined token even when edit ratio is tiny"
        );
        assert!(
            !refined_markup.contains(">today.<"),
            "replaced ASR token must not remain in refined HUD markup"
        );
    }

    #[test]
    fn hud_final_plain_matches_eous_design_spelled_eos_line() {
        let asr = "My design name is going to be EOS design which is spelled EOS.";
        let llm = polish_after_refine(asr, asr);
        let (corrected, _) = dictation_corrected_plain(&llm);
        assert_eq!(
            corrected,
            "My design name is going to be EOUS design which is spelled EOUS."
        );
        let mut markup = String::new();
        for word in asr.split_whitespace() {
            markup.push_str(&format!("<span color=\"#aabbcc\">{word}</span> "));
        }
        let mut orig_words = extract_colored_words(markup.trim_end());
        let asr_words = asr.split_whitespace().count();
        if asr_words > 0 && orig_words.len() > asr_words {
            orig_words = orig_words.split_off(orig_words.len() - asr_words);
        }
        let hud = hud_markup_for_corrected(&corrected, &orig_words);
        assert_eq!(hud_plain_from_markup(&hud), corrected);
        assert!(
            !hud.contains(">EOS design<") && !hud.contains(">EOS<"),
            "HUD must not keep raw ASR EOS when typed line has EOUS"
        );
        assert_eq!(
            dictation_payload_for_test(&corrected, false).trim(),
            corrected
        );
    }

    #[test]
    fn hud_final_plain_matches_eous_design_corrected_line() {
        let asr = "saying EOS design which is spelled EOUS";
        let llm = polish_after_refine(asr, asr);
        let (corrected, _) = dictation_corrected_plain(&llm);
        assert_eq!(
            corrected,
            "saying EOUS design which is spelled EOUS"
        );
        let mut markup = String::new();
        for word in asr.split_whitespace() {
            markup.push_str(&format!("<span color=\"#aabbcc\">{word}</span> "));
        }
        let mut orig_words = extract_colored_words(markup.trim_end());
        let asr_words = asr.split_whitespace().count();
        if asr_words > 0 && orig_words.len() > asr_words {
            orig_words = orig_words.split_off(orig_words.len() - asr_words);
        }
        let hud = hud_markup_for_corrected(&corrected, &orig_words);
        assert_eq!(hud_plain_from_markup(&hud), corrected);
        assert!(hud.contains("EOUS"));
        assert!(
            !hud.contains(">EOS design<") && !hud.contains(">EOS<"),
            "HUD must not keep raw ASR EOS when typed line has EOUS"
        );
        assert_eq!(
            dictation_payload_for_test(&corrected, false).trim(),
            corrected
        );
    }

    #[test]
    fn hud_plain_matches_exported_tax_screenshot_line() {
        use crate::keyboard::apply_eous_design_phrase;
        let asr = "That's the exported tax, but in the graphical amateur interface the the HUD that I can see EOS design and spelled EOS.";
        let corrected = apply_eous_design_phrase(asr);
        let expected = "That's the exported tax, but in the graphical amateur interface the the HUD that I can see EOUS design and spelled EOUS.";
        assert_eq!(corrected, expected);
        let mut markup = String::new();
        for word in asr.split_whitespace() {
            markup.push_str(&format!("<span color=\"#88ff88\">{word}</span> "));
        }
        let mut orig_words = extract_colored_words(markup.trim_end());
        let asr_words = asr.split_whitespace().count();
        if asr_words > 0 && orig_words.len() > asr_words {
            orig_words = orig_words.split_off(orig_words.len() - asr_words);
        }
        let hud = hud_markup_for_corrected(&corrected, &orig_words);
        assert_eq!(hud_plain_from_markup(&hud), corrected);
        assert!(corrected.contains("EOUS design") && corrected.contains("spelled EOUS"));
        assert!(!hud.contains(">EOS design<") && !hud.contains(">EOS<") && !hud.contains(">EOS.</span>"));
        assert_eq!(dictation_payload_for_test(&corrected, false).trim(), corrected);
        if should_apply_live_model_result_to_hud(true, false, "utterance") {
            panic!("late raw partial must not repaint after refined HUD");
        }
    }

    #[test]
    fn hud_plain_matches_screenshot_eous_dictation_line() {
        let asr = "This is me dictating the word eos design and spelling out EOS.";
        let llm = polish_after_refine(asr, asr);
        let (corrected, _) = dictation_corrected_plain(&llm);
        assert!(corrected.contains("EOUS design") && corrected.contains("spelling out EOUS"));
        let mut markup = String::new();
        for word in asr.split_whitespace() {
            markup.push_str(&format!("<span color=\"#88ff88\">{word}</span> "));
        }
        let mut orig_words = extract_colored_words(markup.trim_end());
        let asr_words = asr.split_whitespace().count();
        if asr_words > 0 && orig_words.len() > asr_words {
            orig_words = orig_words.split_off(orig_words.len() - asr_words);
        }
        let raw_markup = orig_words
            .iter()
            .map(|w| format!("<span color=\"{}\">{}</span>", w.color, w.text))
            .collect::<Vec<_>>()
            .join(" ");
        let mut orig_words = extract_colored_words(&raw_markup);
        if asr_words > 0 && orig_words.len() > asr_words {
            orig_words = orig_words.split_off(orig_words.len() - asr_words);
        }
        let hud = hud_markup_for_corrected(&corrected, &orig_words);
        assert_eq!(hud_plain_from_markup(&hud), corrected);
        assert!(
            !hud.contains(">eos<") && !hud.contains(">EOS<"),
            "finished HUD must show EOUS tokens, not raw eos/EOS"
        );
    }

    #[test]
    fn typing_payload_matches_corrected_plain() {
        let corrected = "fix thats grammar now";
        let payload = dictation_payload_for_test(corrected, false);
        assert_eq!(payload, format!("{corrected} "));
        assert_eq!(payload.trim(), corrected);
        let submit_payload = dictation_payload_for_test(corrected, true);
        assert_eq!(submit_payload.trim(), corrected);
        assert!(!submit_payload.ends_with(' '));
    }
}
