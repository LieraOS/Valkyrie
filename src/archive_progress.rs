// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Small modal progress window for archive operations (extract,
// compress). Shows the operation title, the archive/target name,
// a progress bar and a Cancel button. Workers stream percentages
// parsed from 7z's `-bsp1` output; tools without progress output
// (tar) run the bar in pulse mode. Cancellation is a shared flag
// the worker samples while draining the child's stdout.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gtk4::prelude::*;

use crate::i18n::tr;

/// Handle to the live progress window: update the bar from the main
/// loop, query the cancel flag from the worker.
pub struct Progress {
    pub window: gtk4::Window,
    bar: gtk4::ProgressBar,
    cancelled: Arc<AtomicBool>,
}

impl Progress {
    /// Update the bar: `Some(0.0..=1.0)` shows the fraction,
    /// `None` pulses (tools without progress output).
    pub fn update(&self, fraction: Option<f64>) {
        match fraction {
            Some(f) => self.bar.set_fraction(f.clamp(0.0, 1.0)),
            None => self.bar.pulse(),
        }
    }

    /// The shared cancel flag — `Arc` so the worker thread can hold
    /// its own handle (the `Rc<Progress>` itself stays on the UI
    /// thread).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    /// Dismiss the window once the operation finished.
    pub fn finish(&self) {
        self.window.close();
    }
}

/// Build and present the progress window.
/// `title`: window title ("Extracting…"/"Compressing…"),
/// `subtitle`: the line under it (archive/target name).
/// `parent`: widget whose window becomes the transient parent.
pub fn show(parent: &gtk4::Widget, title: &str, subtitle: &str) -> Rc<Progress> {
    let window = gtk4::Window::builder()
        .modal(true)
        .title(title)
        .default_width(360)
        .resizable(false)
        .build();
    if let Some(win) = parent
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
    {
        window.set_transient_for(Some(&win));
    }

    let page = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    page.set_margin_top(16);
    page.set_margin_bottom(16);
    page.set_margin_start(16);
    page.set_margin_end(16);
    page.append(
        &gtk4::Label::builder()
            .label(subtitle)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::Middle)
            .build(),
    );
    let bar = gtk4::ProgressBar::new();
    bar.set_show_text(true);
    page.append(&bar);

    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = gtk4::Button::with_label(&tr("Cancel"));
    cancel.set_halign(gtk4::Align::End);
    {
        let cancelled = cancelled.clone();
        cancel.connect_clicked(move |b| {
            b.set_sensitive(false);
            cancelled.store(true, Ordering::Relaxed);
        });
    }
    page.append(&cancel);
    window.set_child(Some(&page));
    window.present();

    Rc::new(Progress {
        window,
        bar,
        cancelled,
    })
}

/// Parse a percentage out of a 7z `-bsp1` output line
/// (" 42% ", "  7% + name"). Returns `Some(0.0..=1.0)`.
pub fn parse_7z_percent(line: &str) -> Option<f64> {
    let trimmed = line.trim();
    let pct = trimmed.split('%').next()?;
    let value: f64 = pct.trim().parse().ok()?;
    if trimmed.contains('%') && (0.0..=100.0).contains(&value) {
        Some(value / 100.0)
    } else {
        None
    }
}

/// Shared async child pump: drain `child`'s stdout line-wise on a
/// worker thread, forward parsed percentages and the final result
/// over the channel. `on_line` decides per tool output what a
/// percentage looks like; cancellation kills the child.
pub fn pump_child(
    mut child: std::process::Child,
    cancelled: Arc<AtomicBool>,
    tx: std::sync::mpsc::Sender<ProgressMsg>,
    parse: impl Fn(&str) -> Option<f64> + Send + 'static,
    then: impl FnOnce(std::process::ExitStatus, String) -> Result<(), String> + Send + 'static,
) {
    use std::io::{BufRead, BufReader};
    std::thread::spawn(move || {
        crate::job_priority::background();
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines() {
                if cancelled.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    break;
                }
                if let Ok(line) = line {
                    if let Some(f) = parse(&line) {
                        let _ = tx.send(ProgressMsg::Fraction(f));
                    }
                } else {
                    break;
                }
            }
        }
        let result = if cancelled.load(Ordering::Relaxed) {
            let _ = child.wait();
            Err("cancelled".to_string())
        } else {
            match child.wait() {
                Ok(status) if status.success() => {
                    let stderr = child
                        .stderr
                        .map(|mut s| {
                            let mut b = String::new();
                            let _ = std::io::Read::read_to_string(&mut s, &mut b);
                            b
                        })
                        .unwrap_or_default();
                    then(status, stderr)
                }
                Ok(_) => {
                    let stderr = child
                        .stderr
                        .map(|mut s| {
                            let mut b = String::new();
                            let _ = std::io::Read::read_to_string(&mut s, &mut b);
                            b
                        })
                        .unwrap_or_default();
                    Err(format!("tool failed: {stderr}"))
                }
                Err(e) => Err(format!("wait: {e}")),
            }
        };
        let _ = tx.send(ProgressMsg::Done(result));
    });
}

/// Messages from the pump thread to the UI poll.
pub enum ProgressMsg {
    /// Determinate progress 0.0..=1.0.
    Fraction(f64),
    /// Child exited: Ok = success, Err carries the tool's stderr or
    /// the literal "cancelled" when the user aborted.
    Done(Result<(), String>),
}
