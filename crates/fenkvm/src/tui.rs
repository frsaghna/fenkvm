//! `fenkvm tui` — dashboard + config editor.
//! j/k or arrows move, h/l or arrows change, Enter on Connect
//! exits TUI and connects, s saves (changes also auto-save),
//! q/Esc quits. Audio output cycles PipeWire sinks from pactl.

use crate::config::Config;
use crate::setup::status_lines;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use std::cell::Cell;
use std::io;
use std::process::Command;

pub enum TuiExit {
    Quit,
    Connect,
}

fn audio_sinks() -> Vec<String> {
    let mut sinks = vec!["default".to_string()];
    let mut cmd = Command::new("pactl");
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        cmd.env("XDG_RUNTIME_DIR", "/run/user/1000");
    }
    if let Ok(out) = cmd.args(["list", "sinks", "short"]).output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(name) = line.split('\t').nth(1) {
                if name != "fenkvm-audio" {
                    sinks.push(name.to_string());
                }
            }
        }
    }
    sinks
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Connect,
    Role,
    ConnectVia,
    AutoBitrate,
    Bitrate,
    Qp,
    Fps,
    Vsync,
    Fullscreen,
    DisplayBehavior,
    Audio,
    AudioOutput,
    AudioBitrate,
    AudioInput,
    InputTrackpad,
    InputKeyboard,
    InputMouse,
    Autostart,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::Connect => "Connect",
            Field::Role => "Role",
            Field::ConnectVia => "Connect via",
            Field::AutoBitrate => "Auto bitrate",
            Field::Bitrate => "Bitrate Mbps",
            Field::Qp => "QP",
            Field::Fps => "FPS",
            Field::Vsync => "Vsync",
            Field::Fullscreen => "Fullscreen",
            Field::DisplayBehavior => "Display behavior",
            Field::Audio => "Audio",
            Field::AudioOutput => "Audio output",
            Field::AudioBitrate => "Audio bitrate kbps",
            Field::AudioInput => "Audio input",
            Field::InputTrackpad => "Input trackpad",
            Field::InputKeyboard => "Input keyboard",
            Field::InputMouse => "Input mouse",
            Field::Autostart => "Autostart",
        }
    }

    fn hint(self, cfg: &Config) -> &'static str {
        match self {
            Field::Connect => "client: Enter connects to host, both shifts release",
            Field::Role => "shared: switch host/client settings shown here; config values are kept",
            Field::ConnectVia => "client: lan direct home, tailscale anywhere",
            Field::AutoBitrate if cfg.role == "host" => {
                "host: adapt encoder to client loss/jitter; fixed bitrate is ceiling/start and locked"
            }
            Field::AutoBitrate => {
                "client: request auto bitrate; host fixed bitrate stays host-owned ceiling/start"
            }
            Field::Bitrate if cfg.auto_bitrate => {
                "host: locked while auto bitrate on, turn auto off to adjust fixed bitrate"
            }
            Field::Bitrate => "host: video bitrate cap, higher sharper, more bandwidth",
            Field::Qp => "host: qp quantization, lower sharper bigger, higher blurrier smaller",
            Field::Fps => "host: capture frame rate, 60 native feel",
            Field::Vsync => "client: vsync smoother, adds up to one frame delay",
            Field::Fullscreen => "client: fullscreen window on open",
            Field::DisplayBehavior => "host: disable physical monitor, dpms off, or leave it",
            Field::Audio => "client: receive host audio on this machine",
            Field::AudioOutput => "client: audio output device on this machine",
            Field::AudioBitrate => "host: opus audio bitrate, 128 plenty",
            Field::AudioInput => {
                "client: mic to host as fenkvm-mic source, off by default, headphones avoid echo"
            }
            Field::InputTrackpad => "client: raw trackpad stream, gestures native",
            Field::InputKeyboard => "client: raw keyboard stream, Fn keys included",
            Field::InputMouse => "client: relative mouse stream if a mouse is plugged in",
            Field::Autostart => "host: services start with graphical session",
        }
    }
}

/// Fields owned by each role. Auto bitrate is intentionally on both:
/// either side may enable it, while fixed bitrate remains host-owned.
fn fields_for(role: &str) -> &'static [Field] {
    const HOST: &[Field] = &[
        Field::Role,
        Field::AutoBitrate,
        Field::Bitrate,
        Field::Qp,
        Field::Fps,
        Field::DisplayBehavior,
        Field::AudioBitrate,
        Field::Autostart,
    ];
    const CLIENT: &[Field] = &[
        Field::Connect,
        Field::Role,
        Field::ConnectVia,
        Field::AutoBitrate,
        Field::Vsync,
        Field::Fullscreen,
        Field::Audio,
        Field::AudioOutput,
        Field::AudioInput,
        Field::InputTrackpad,
        Field::InputKeyboard,
        Field::InputMouse,
    ];
    if role == "host" {
        HOST
    } else {
        CLIENT
    }
}

fn value(cfg: &Config, field: Field) -> String {
    match field {
        Field::Connect => format!("-> {} (Enter)", cfg.connect_addr()),
        Field::Role => cfg.role.clone(),
        Field::ConnectVia => cfg.connect_via.clone(),
        Field::AutoBitrate => cfg.auto_bitrate.to_string(),
        Field::Bitrate if cfg.auto_bitrate => format!("{} (locked)", cfg.bitrate_mbps),
        Field::Bitrate => cfg.bitrate_mbps.to_string(),
        Field::Qp => cfg.qp.to_string(),
        Field::Fps => cfg.fps.to_string(),
        Field::Vsync => cfg.vsync.to_string(),
        Field::Fullscreen => cfg.fullscreen.to_string(),
        Field::DisplayBehavior => cfg.display_behavior.clone(),
        Field::Audio => cfg.audio_enabled.to_string(),
        Field::AudioOutput => cfg.audio_output.clone(),
        Field::AudioBitrate => cfg.audio_bitrate_kbps.to_string(),
        Field::AudioInput => cfg.audio_input_enabled.to_string(),
        Field::InputTrackpad => cfg.input_trackpad.to_string(),
        Field::InputKeyboard => cfg.input_keyboard.to_string(),
        Field::InputMouse => cfg.input_mouse.to_string(),
        Field::Autostart => cfg.autostart.to_string(),
    }
}

fn cycle(cur: &str, options: &[&str], dir: i32) -> String {
    let pos = options.iter().position(|o| *o == cur).unwrap_or(0) as i32;
    let next = (pos + dir).rem_euclid(options.len() as i32) as usize;
    options[next].to_string()
}

fn adjust(cfg: &mut Config, field: Field, dir: i32, sinks: &[String]) {
    match field {
        Field::Connect => {}
        Field::Role => cfg.role = cycle(&cfg.role, &["client", "host"], dir),
        Field::ConnectVia => cfg.connect_via = cycle(&cfg.connect_via, &["lan", "tailscale"], dir),
        Field::AutoBitrate => cfg.auto_bitrate = !cfg.auto_bitrate,
        // Fixed bitrate is locked while auto bitrate is on.
        Field::Bitrate if !cfg.auto_bitrate => {
            cfg.bitrate_mbps = (cfg.bitrate_mbps as i32 + dir * 5).clamp(5, 80) as u32
        }
        Field::Bitrate => {}
        Field::Qp => cfg.qp = (cfg.qp as i32 + dir).clamp(10, 35) as u32,
        Field::Fps => cfg.fps = if dir > 0 { 60 } else { 30 },
        Field::Vsync => cfg.vsync = !cfg.vsync,
        Field::Fullscreen => cfg.fullscreen = !cfg.fullscreen,
        Field::DisplayBehavior => {
            cfg.display_behavior = cycle(&cfg.display_behavior, &["disable", "dpms", "none"], dir)
        }
        Field::Audio => cfg.audio_enabled = !cfg.audio_enabled,
        Field::AudioOutput => {
            let opts: Vec<&str> = sinks.iter().map(String::as_str).collect();
            cfg.audio_output = cycle(&cfg.audio_output, &opts, dir);
        }
        Field::AudioBitrate => {
            cfg.audio_bitrate_kbps =
                (cfg.audio_bitrate_kbps as i32 + dir * 32).clamp(32, 256) as u32
        }
        Field::AudioInput => cfg.audio_input_enabled = !cfg.audio_input_enabled,
        Field::InputTrackpad => cfg.input_trackpad = !cfg.input_trackpad,
        Field::InputKeyboard => cfg.input_keyboard = !cfg.input_keyboard,
        Field::InputMouse => cfg.input_mouse = !cfg.input_mouse,
        Field::Autostart => cfg.autostart = !cfg.autostart,
    }
}

fn selected_field(cfg: &Config, selected: usize) -> Field {
    let fields = fields_for(&cfg.role);
    fields[selected.min(fields.len() - 1)]
}

fn adjust_selected(cfg: &mut Config, selected: &mut usize, dir: i32, sinks: &[String]) {
    let field = selected_field(cfg, *selected);
    adjust(cfg, field, dir, sinks);
    if field == Field::Role {
        // Keep selection on Role after the visible field set changes.
        *selected = fields_for(&cfg.role)
            .iter()
            .position(|f| *f == Field::Role)
            .unwrap_or(0);
    }
}

pub fn run() -> io::Result<TuiExit> {
    let mut cfg = Config::load();
    let sinks = audio_sinks();
    let status = status_lines();
    let mut selected = 0usize;
    let mut message = format!("config: {}", Config::path().display());

    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture
    )?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    let list_rect = Cell::new(Rect::default());
    let exit = loop {
        terminal.draw(|frame| {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(status.len() as u16 + 2),
                    Constraint::Min(8),
                    Constraint::Length(5),
                ])
                .split(frame.area());
            let title = Paragraph::new("fenkvm — LAN KVM that feels native")
                .style(Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD))
                .block(Block::default().borders(Borders::ALL).title(" dashboard "));
            frame.render_widget(title, chunks[0]);
            let status_widget = Paragraph::new(status.join("\n"))
                .block(Block::default().borders(Borders::ALL).title(" status "));
            frame.render_widget(status_widget, chunks[1]);
            let fields = fields_for(&cfg.role);
            let selected = selected.min(fields.len() - 1);
            let items: Vec<ListItem> = fields.iter().enumerate().map(|(i, f)| {
                let marker = if i == selected { "> " } else { "  " };
                let style = if *f == Field::Bitrate && cfg.auto_bitrate {
                    // Locked while auto bitrate is on.
                    Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM)
                } else if i == selected {
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(format!("{marker}{:<20} {}", f.label(), value(&cfg, *f))).style(style)
            }).collect();
            let settings_title = if cfg.role == "host" {
                " host settings (auto-saved) "
            } else {
                " client settings (auto-saved) "
            };
            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(settings_title));
            list_rect.set(chunks[2]);
            frame.render_widget(list, chunks[2]);
            let hint = selected_field(&cfg, selected).hint(&cfg);
            let help = Paragraph::new(format!(
                "{hint}\nj/k move  h/l change  click select/change  wheel change  Enter connect  q quit\n{message}"))
                .block(Block::default().borders(Borders::ALL).title(" hint "));
            frame.render_widget(help, chunks[3]);
        })?;

        match event::read()? {
            Event::Mouse(mouse) => {
                let r = list_rect.get();
                // Inner rows of the settings list (inside borders).
                let inside = mouse.column > r.x
                    && mouse.column < r.x + r.width.saturating_sub(1)
                    && mouse.row > r.y
                    && mouse.row < r.y + r.height.saturating_sub(1);
                if inside {
                    let row = (mouse.row - r.y - 1) as usize;
                    let fields = fields_for(&cfg.role);
                    if row < fields.len() {
                        match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                if fields[row] == Field::Connect {
                                    let _ = cfg.save();
                                    break TuiExit::Connect;
                                }
                                if row == selected {
                                    adjust_selected(&mut cfg, &mut selected, 1, &sinks);
                                    let _ = cfg.save();
                                } else {
                                    selected = row;
                                }
                            }
                            MouseEventKind::Down(MouseButton::Right) => {
                                selected = row;
                                if fields[row] != Field::Connect {
                                    adjust_selected(&mut cfg, &mut selected, -1, &sinks);
                                    let _ = cfg.save();
                                }
                            }
                            MouseEventKind::ScrollUp => {
                                selected = row;
                                if fields[row] != Field::Connect {
                                    adjust_selected(&mut cfg, &mut selected, 1, &sinks);
                                    let _ = cfg.save();
                                }
                            }
                            MouseEventKind::ScrollDown => {
                                selected = row;
                                if fields[row] != Field::Connect {
                                    adjust_selected(&mut cfg, &mut selected, -1, &sinks);
                                    let _ = cfg.save();
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break TuiExit::Quit,
                    KeyCode::Char('j') | KeyCode::Down => {
                        selected = (selected + 1).min(fields_for(&cfg.role).len() - 1);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                    }
                    KeyCode::Char('h') | KeyCode::Left => {
                        adjust_selected(&mut cfg, &mut selected, -1, &sinks);
                        let _ = cfg.save();
                    }
                    KeyCode::Char('l') | KeyCode::Right => {
                        adjust_selected(&mut cfg, &mut selected, 1, &sinks);
                        let _ = cfg.save();
                    }
                    KeyCode::Enter => {
                        if selected_field(&cfg, selected) == Field::Connect {
                            let _ = cfg.save();
                            break TuiExit::Connect;
                        }
                        adjust_selected(&mut cfg, &mut selected, 1, &sinks);
                        let _ = cfg.save();
                    }
                    KeyCode::Char('s') => {
                        if let Ok(path) = cfg.save() {
                            message = format!("saved {}", path.display());
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    };

    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::event::DisableMouseCapture,
        crossterm::terminal::LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_fields_are_separated() {
        let host = fields_for("host");
        assert!(host.contains(&Field::Bitrate));
        assert!(host.contains(&Field::DisplayBehavior));
        assert!(host.contains(&Field::Autostart));
        assert!(!host.contains(&Field::Connect));
        assert!(!host.contains(&Field::InputTrackpad));

        let client = fields_for("client");
        assert!(client.contains(&Field::Connect));
        assert!(client.contains(&Field::AudioOutput));
        assert!(client.contains(&Field::InputMouse));
        assert!(!client.contains(&Field::Bitrate));
        assert!(!client.contains(&Field::DisplayBehavior));

        assert!(host.contains(&Field::AutoBitrate));
        assert!(client.contains(&Field::AutoBitrate));
    }

    #[test]
    fn role_switch_keeps_selection_on_role() {
        let mut cfg = Config::default();
        let mut selected = 1;
        adjust_selected(&mut cfg, &mut selected, 1, &[]);
        assert_eq!(cfg.role, "host");
        assert_eq!(selected_field(&cfg, selected), Field::Role);
        adjust_selected(&mut cfg, &mut selected, 1, &[]);
        assert_eq!(cfg.role, "client");
        assert_eq!(selected_field(&cfg, selected), Field::Role);
    }
}
