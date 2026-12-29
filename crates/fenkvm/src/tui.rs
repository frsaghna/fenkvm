//! `fenkvm tui` — dashboard + config editor.
//! j/k or arrows move, h/l or arrows change, Enter on Connect
//! exits TUI and connects, s saves (changes also auto-save),
//! q/Esc quits. Audio output cycles PipeWire sinks from pactl.

use crate::config::Config;
use crate::setup::status_lines;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use std::cell::Cell;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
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

struct Field {
    label: &'static str,
}

const FIELDS: &[Field] = &[
    Field { label: "Connect" },
    Field { label: "Role" },
    Field { label: "Connect via" },
    Field { label: "Auto bitrate" },
    Field { label: "Bitrate Mbps" },
    Field { label: "QP" },
    Field { label: "FPS" },
    Field { label: "Vsync" },
    Field { label: "Fullscreen" },
    Field { label: "Display behavior" },
    Field { label: "Audio" },
    Field { label: "Audio output" },
    Field { label: "Audio bitrate kbps" },
    Field { label: "Audio input" },
    Field { label: "Input trackpad" },
    Field { label: "Input keyboard" },
    Field { label: "Input mouse" },
    Field { label: "Autostart" },
];

fn value(cfg: &Config, idx: usize) -> String {
    match idx {
        0 => format!("-> {} (Enter)", cfg.connect_addr()),
        1 => cfg.role.clone(),
        2 => cfg.connect_via.clone(),
        3 => cfg.auto_bitrate.to_string(),
        4 => if cfg.auto_bitrate {
            format!("{} (locked)", cfg.bitrate_mbps)
        } else {
            cfg.bitrate_mbps.to_string()
        },
        5 => cfg.qp.to_string(),
        6 => cfg.fps.to_string(),
        7 => cfg.vsync.to_string(),
        8 => cfg.fullscreen.to_string(),
        9 => cfg.display_behavior.clone(),
        10 => cfg.audio_enabled.to_string(),
        11 => cfg.audio_output.clone(),
        12 => cfg.audio_bitrate_kbps.to_string(),
        13 => cfg.audio_input_enabled.to_string(),
        14 => cfg.input_trackpad.to_string(),
        15 => cfg.input_keyboard.to_string(),
        16 => cfg.input_mouse.to_string(),
        17 => cfg.autostart.to_string(),
        _ => String::new(),
    }
}

fn cycle(cur: &str, options: &[&str], dir: i32) -> String {
    let pos = options.iter().position(|o| *o == cur).unwrap_or(0) as i32;
    let next = (pos + dir).rem_euclid(options.len() as i32) as usize;
    options[next].to_string()
}

fn adjust(cfg: &mut Config, idx: usize, dir: i32, sinks: &[String]) {
    match idx {
        1 => cfg.role = cycle(&cfg.role, &["client", "host"], dir),
        2 => cfg.connect_via = cycle(&cfg.connect_via, &["lan", "tailscale"], dir),
        3 => cfg.auto_bitrate = !cfg.auto_bitrate,
        // Fixed bitrate is locked while auto bitrate is on.
        4 => if !cfg.auto_bitrate {
            cfg.bitrate_mbps = (cfg.bitrate_mbps as i32 + dir * 5).clamp(5, 80) as u32
        },
        5 => cfg.qp = (cfg.qp as i32 + dir).clamp(10, 35) as u32,
        6 => cfg.fps = if dir > 0 { 60 } else { 30 },
        7 => cfg.vsync = !cfg.vsync,
        8 => cfg.fullscreen = !cfg.fullscreen,
        9 => cfg.display_behavior = cycle(&cfg.display_behavior, &["disable", "dpms", "none"], dir),
        10 => cfg.audio_enabled = !cfg.audio_enabled,
        11 => {
            let opts: Vec<&str> = sinks.iter().map(String::as_str).collect();
            cfg.audio_output = cycle(&cfg.audio_output, &opts, dir);
        }
        12 => cfg.audio_bitrate_kbps = (cfg.audio_bitrate_kbps as i32 + dir * 32).clamp(32, 256) as u32,
        13 => cfg.audio_input_enabled = !cfg.audio_input_enabled,
        14 => cfg.input_trackpad = !cfg.input_trackpad,
        15 => cfg.input_keyboard = !cfg.input_keyboard,
        16 => cfg.input_mouse = !cfg.input_mouse,
        17 => cfg.autostart = !cfg.autostart,
        _ => {}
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
    crossterm::execute!(stdout, crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture)?;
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
            let items: Vec<ListItem> = FIELDS.iter().enumerate().map(|(i, f)| {
                let marker = if i == selected { "> " } else { "  " };
                let style = if i == 4 && cfg.auto_bitrate {
                    // Locked while auto bitrate is on.
                    Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM)
                } else if i == selected {
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                ListItem::new(format!("{marker}{:<20} {}", f.label, value(&cfg, i))).style(style)
            }).collect();
            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(" settings (auto-saved) "));
            list_rect.set(chunks[2]);
            frame.render_widget(list, chunks[2]);
            let hint = match selected {
                0 => "Enter connects to host, both shifts release",
                1 => "host streams, client connects and grabs input",
                2 => "lan direct home, tailscale anywhere",
                3 => "auto bitrate adapts to loss/jitter, drop fast recover slow, fixed bitrate locked",
                4 if cfg.auto_bitrate => "locked while auto bitrate on, turn auto off to adjust fixed bitrate",
                4 => "video bitrate cap, higher sharper, more bandwidth",
                5 => "qp quantization, lower sharper bigger, higher blurrier smaller",
                6 => "capture frame rate, 60 native feel",
                7 => "vsync smoother, adds up to one frame delay",
                8 => "fullscreen client window on open",
                9 => "disable physical monitor, dpms off, or leave it",
                10 => "host audio to client speakers",
                11 => "client audio output device",
                12 => "opus audio bitrate, 128 plenty",
                13 => "mic to host as fenkvm-mic source, off by default, headphones avoid echo",
                14 => "raw trackpad stream, gestures native",
                15 => "raw keyboard stream, Fn keys included",
                16 => "relative mouse stream if a mouse is plugged in",
                _ => "host services start with graphical session",
            };
            let help = Paragraph::new(format!(
                "{hint}\nj/k move  h/l change  click select/change  wheel change  Enter connect  q quit\n{message}"))
                .block(Block::default().borders(Borders::ALL).title(" hint "));
            frame.render_widget(help, chunks[3]);
        })?;

        match event::read()? {
          Event::Mouse(mouse) => {
            let r = list_rect.get();
            // Inner rows of the settings list (inside borders).
            let inside = mouse.column > r.x && mouse.column < r.x + r.width.saturating_sub(1)
                && mouse.row > r.y && mouse.row < r.y + r.height.saturating_sub(1);
            if inside {
                let row = (mouse.row - r.y - 1) as usize;
                if row < FIELDS.len() {
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            if row == 0 {
                                let _ = cfg.save();
                                break TuiExit::Connect;
                            }
                            if row == selected {
                                adjust(&mut cfg, selected, 1, &sinks);
                                let _ = cfg.save();
                            } else {
                                selected = row;
                            }
                        }
                        MouseEventKind::Down(MouseButton::Right) => {
                            selected = row;
                            if row != 0 {
                                adjust(&mut cfg, selected, -1, &sinks);
                                let _ = cfg.save();
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            selected = row;
                            if row != 0 {
                                adjust(&mut cfg, selected, 1, &sinks);
                                let _ = cfg.save();
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            selected = row;
                            if row != 0 {
                                adjust(&mut cfg, selected, -1, &sinks);
                                let _ = cfg.save();
                            }
                        }
                        _ => {}
                    }
                }
            }
          }
          Event::Key(key) => {
            if key.kind != KeyEventKind::Press { continue; }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break TuiExit::Quit,
                KeyCode::Char('j') | KeyCode::Down => {
                    selected = (selected + 1).min(FIELDS.len() - 1);
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                }
                KeyCode::Char('h') | KeyCode::Left => {
                    adjust(&mut cfg, selected, -1, &sinks);
                    let _ = cfg.save();
                }
                KeyCode::Char('l') | KeyCode::Right => {
                    adjust(&mut cfg, selected, 1, &sinks);
                    let _ = cfg.save();
                }
                KeyCode::Enter => {
                    if selected == 0 {
                        let _ = cfg.save();
                        break TuiExit::Connect;
                    }
                    adjust(&mut cfg, selected, 1, &sinks);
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
    crossterm::execute!(terminal.backend_mut(),
        crossterm::event::DisableMouseCapture,
        crossterm::terminal::LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(exit)
}
