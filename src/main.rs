// SPDX-License-Identifier: GPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>

//! Gantry — a themed, animated greetd greeter for the Linux console.
//!
//! Gantry runs as greetd's greeter on a bare VT (or inside a kiosk
//! terminal), draws a login screen, and relays the PAM conversation to
//! greetd. It never authenticates anyone itself.
//!
//! Alongside the greeter it ships a small dual-mode CLI (`session list`,
//! `user list`, `schema`, `describe`) that follows the Spacecraft CLI
//! Standard: JSON for agents, tagged text for people.
//!
//! Memory allocator: the system allocator is kept on purpose. A login
//! screen allocates almost nothing per frame, and swapping in mimalloc
//! would add a C dependency to an otherwise all-Rust binary.

mod app;
mod art;
mod auth;
mod caps;
mod config;
mod fingerprint;
mod fx;
mod introspect;
mod keys;
mod linear;
mod output;
mod sessions;
mod state;
mod termproto;
mod theme;
mod ui;
mod vtfont;

use std::ffi::OsString;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use clap::error::ErrorKind;
use clap::{Parser, Subcommand};
use ratatui::crossterm::event::{self, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers};
use serde_json::{Value, json};

use crate::app::{App, AppInit, Level, Phase};
use crate::config::Config;
use crate::output::{AppError, ErrorCode, Format, Listing, Reporter, Severity};
use crate::termproto::{Active, Overrides, TermEnv};
use crate::theme::{ColorMode, Registry, ThemeInputs};

const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    "\nMaintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>",
    "\nProject: https://github.com/Spacecraft-Software/Gantry",
    "\nLicense: GPL-3.0-or-later"
);

/// Command line.
#[derive(Debug, Parser)]
#[command(
    name = "gantry",
    disable_version_flag = true,
    about,
    after_help = concat!(
        "Examples:\n",
        "  gantry --test                     try the greeter against a simulated greetd\n",
        "  gantry session list --json        sessions as a JSON envelope\n",
        "  gantry describe                   capability manifest for agents\n\n",
        "Gantry — https://github.com/Spacecraft-Software/Gantry\n",
        "Maintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>"
    )
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per command-line switch"
)]
struct Cli {
    /// Run against a simulated greetd; nothing is authenticated or started.
    #[arg(long)]
    test: bool,
    /// With --test, simulate a fingerprint reader: F9 is a matching finger, F10 a wrong one.
    #[arg(long, requires = "test")]
    test_fingerprint: bool,
    /// Configuration file.
    #[arg(long, global = true, default_value = config::DEFAULT_PATH)]
    config: PathBuf,
    /// Theme slug (overrides config and `SPACECRAFT_THEME`).
    #[arg(long)]
    theme: Option<String>,
    /// Force accessible linear mode.
    #[arg(long, overrides_with = "no_accessible")]
    accessible: bool,
    /// Force the full-screen interface (ignored when an agent is driving).
    #[arg(long)]
    no_accessible: bool,
    /// Start in the screensaver.
    #[arg(long)]
    screensaver: bool,
    /// Terminal protocol overrides, e.g. `-graphics,+progress`; names:
    /// keyboard, graphics, animation, clipboard, clipboard-rich, progress,
    /// pointer, all. `SPACECRAFT_TERM_PROTOCOLS` takes the same list; this flag wins.
    #[arg(long, global = true, value_name = "LIST", allow_hyphen_values = true)]
    term_protocols: Option<String>,
    /// Write a structured log to this file (never contains passwords).
    #[arg(long)]
    log: Option<PathBuf>,

    /// Print data as JSON (alias for `--format json`).
    #[arg(long, global = true)]
    json: bool,
    /// Output format: json, jsonl or csv.
    #[arg(long, global = true, value_name = "FORMAT")]
    format: Option<String>,
    /// Only these fields, comma-separated.
    #[arg(long, global = true, value_delimiter = ',', value_name = "FIELDS")]
    fields: Vec<String>,
    /// Report everything on stderr, including narration.
    #[arg(long, short, global = true, conflicts_with = "quiet")]
    verbose: bool,
    /// Report errors only.
    #[arg(long, short, global = true)]
    quiet: bool,
    /// Never colour diagnostics (same as `--color never`).
    #[arg(long, global = true)]
    no_color: bool,
    /// When to colour diagnostics.
    #[arg(long, global = true, value_name = "WHEN", value_parser = ["never", "always", "auto"])]
    color: Option<String>,
    /// Accepted for consistency; Gantry prints no relative times.
    #[arg(long, global = true)]
    absolute_time: bool,
    /// NUL-delimit the first field of each record, for `xargs -0`.
    #[arg(long, short = '0', global = true)]
    print0: bool,
    /// Accepted for consistency; no Gantry command writes or deletes.
    #[arg(long, global = true)]
    dry_run: bool,
    /// Accepted for consistency; no Gantry command asks for confirmation.
    #[arg(long, global = true)]
    yes: bool,
    /// Accepted for consistency; no Gantry command needs forcing.
    #[arg(long, global = true)]
    force: bool,
    /// Print version, maintainer and project URL.
    #[arg(long, short = 'V')]
    version: bool,
    #[command(subcommand)]
    command: Option<Sub>,
}

/// Non-interactive subcommands (Standard §18.2.3), noun then verb.
#[derive(Debug, Subcommand)]
enum Sub {
    /// Sessions the greeter can start.
    #[command(after_help = concat!(
        "Examples:\n  gantry session list\n  gantry session list --json --fields name,kind\n\n",
        "Gantry — https://github.com/Spacecraft-Software/Gantry\n",
        "Maintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>"
    ))]
    Session {
        #[command(subcommand)]
        verb: Verb,
    },
    /// Local users that may log in.
    #[command(after_help = concat!(
        "Examples:\n  gantry user list\n  gantry user list --json --fields name,uid\n\n",
        "Gantry — https://github.com/Spacecraft-Software/Gantry\n",
        "Maintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>"
    ))]
    User {
        #[command(subcommand)]
        verb: Verb,
    },
    /// Print JSON Schema for every command, or one noun or verb.
    #[command(after_help = concat!(
        "Examples:\n  gantry schema\n  gantry schema session list --format anthropic\n\n",
        "Gantry — https://github.com/Spacecraft-Software/Gantry\n",
        "Maintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>"
    ))]
    Schema {
        /// Optional noun and verb.
        words: Vec<String>,
    },
    /// Print the capability manifest and how this run resolved its environment.
    #[command(after_help = concat!(
        "Examples:\n  gantry describe\n  gantry describe --term-protocols=-all\n\n",
        "Gantry — https://github.com/Spacecraft-Software/Gantry\n",
        "Maintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>"
    ))]
    Describe,
    /// The screensaver on its own, for a desktop's idle hook or a screen locker.
    #[command(after_help = concat!(
        "Examples:\n  gantry saver run\n  gantry saver run --effect matrix --fps 15\n\n",
        "Gantry — https://github.com/Spacecraft-Software/Gantry\n",
        "Maintained by Mohamed Hammad <Mohamed.Hammad@SpacecraftSoftware.org>"
    ))]
    Saver {
        #[command(subcommand)]
        verb: SaverVerb,
    },
    /// Legacy spelling of `session list`.
    #[command(hide = true)]
    Sessions,
    /// Legacy spelling of `user list`.
    #[command(hide = true)]
    Users,
}

/// The only verb Gantry's data nouns have.
#[derive(Debug, Clone, Copy, Subcommand)]
enum Verb {
    /// Enumerate records.
    List,
}

/// What the screensaver can do.
#[derive(Debug, Subcommand)]
enum SaverVerb {
    /// Show the screensaver full-screen until a key, a click or a mouse move.
    Run(SaverArgs),
}

/// `saver run` options.
#[derive(Debug, clap::Args)]
struct SaverArgs {
    /// Background effect: fire, matrix, starfield, plasma or none
    /// (default: `[general] effect` in the config).
    #[arg(long, value_name = "EFFECT")]
    effect: Option<String>,
    /// Theme slug (overrides config and `SPACECRAFT_THEME`).
    #[arg(long)]
    theme: Option<String>,
    /// Frames per second, 1-30. Effects advance once per frame, so fewer
    /// frames also mean slower motion, for less power.
    #[arg(long, default_value_t = app::FPS, value_parser = clap::value_parser!(u64).range(1..=30))]
    fps: u64,
    /// No motion: the clock, the date and the art, redrawn twice a second.
    /// Also chosen by accessible mode (`SPACECRAFT_A11Y=1`, the config, or its hints).
    #[arg(long)]
    still: bool,
}

/// Which §18.1 source decided accessible mode.
#[derive(Debug, Clone, Copy)]
enum A11ySource {
    Flag,
    Environment,
    Config,
    Hint,
    Unset,
}

fn resolve_accessible(cli: &Cli, cfg: &Config) -> (bool, A11ySource) {
    if cli.accessible {
        return (true, A11ySource::Flag);
    }
    if cli.no_accessible {
        return (false, A11ySource::Flag);
    }
    match std::env::var("SPACECRAFT_A11Y").as_deref() {
        Ok("1") => return (true, A11ySource::Environment),
        Ok("0") => return (false, A11ySource::Environment),
        _ => {}
    }
    if let Some(on) = cfg.accessibility.enabled {
        return (on, A11ySource::Config);
    }
    // Unambiguous hints only; NO_COLOR alone selects the mono theme instead.
    let dumb = std::env::var("TERM").is_ok_and(|t| t == "dumb");
    // Both modules must be named: `gail` or `atk` alone is not the AT-SPI bridge.
    let atk = std::env::var("GTK_MODULES").is_ok_and(|m| {
        let parts: Vec<&str> = m.split(':').collect();
        parts.contains(&"gail") && parts.contains(&"atk")
    });
    if dumb || atk {
        return (true, A11ySource::Hint);
    }
    (false, A11ySource::Unset)
}

fn init_logging(path: Option<&PathBuf>) -> Result<(), String> {
    let Some(path) = path else { return Ok(()) };
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| {
            format!(
                "cannot open log file `{}`: {e}",
                output::sanitize(&path.display().to_string())
            )
        })?;
    let _ = tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(file))
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("GANTRY_LOG")
                .unwrap_or_else(|_unset| "info".into()),
        )
        .try_init();
    Ok(())
}

/// Facts read off the raw arguments before clap runs, so even a usage error
/// can be reported in the right dialect.
struct Peek {
    command: String,
    machine: bool,
}

impl Peek {
    fn new(args: &[OsString]) -> Self {
        let words: Vec<String> = args
            .iter()
            .skip(1)
            .map(|a| output::sanitize(&a.to_string_lossy()))
            .collect();
        let machine = words
            .iter()
            .any(|w| w == "--json" || w == "--format" || w.starts_with("--format="));
        let command = std::iter::once(output::TOOL.to_owned())
            .chain(words)
            .collect::<Vec<_>>()
            .join(" ");
        Self { command, machine }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    let peek = Peek::new(&args);
    let agent = output::agent_from_process();
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) => {
            e.exit()
        }
        Err(e) => {
            let text = e.to_string();
            let first = text.lines().next().unwrap_or_default();
            let message = output::sanitize(first.strip_prefix("error: ").unwrap_or(first));
            let err = AppError::usage(message, "gantry --help");
            let reporter = Reporter::bootstrap(peek.machine || agent, peek.command);
            reporter.error(&err);
            return ExitCode::from(err.code.exit_code());
        }
    };

    let stdout_tty = io::stdout().is_terminal();
    let machine =
        cli.json || cli.format.is_some() || agent || (cli.command.is_some() && !stdout_tty);
    let reporter = Reporter {
        machine,
        floor: output::severity_floor(cli.quiet, cli.verbose, agent),
        color: output::color_from_process(cli.color.as_deref(), cli.no_color, agent),
        command: peek.command,
    };
    install_panic_report(&reporter);

    match run(&cli, &reporter, agent, stdout_tty) {
        Ok(Exit::Done) => ExitCode::SUCCESS,
        Ok(Exit::Signal(n)) => ExitCode::from(u8::try_from(128 + n).unwrap_or(1)),
        Err(err) => {
            reporter.error(&err);
            ExitCode::from(err.code.exit_code())
        }
    }
}

/// In machine mode a panic must still produce the structured error on
/// stderr and a non-zero exit. The payload is never echoed: it could hold
/// anything the program was handling.
fn install_panic_report(reporter: &Reporter) {
    if !reporter.machine {
        return;
    }
    let reporter = reporter.clone();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let place = info
            .location()
            .map_or_else(String::new, |l| format!(" at {}:{}", l.file(), l.line()));
        reporter.error(&AppError {
            code: ErrorCode::InternalError,
            message: format!("unexpected panic{place}"),
            hint: None,
        });
        previous(info);
        std::process::exit(i32::from(ErrorCode::InternalError.exit_code()));
    }));
}

/// How a successful run ended.
enum Exit {
    Done,
    Signal(i32),
}

fn run(cli: &Cli, reporter: &Reporter, agent: bool, stdout_tty: bool) -> Result<Exit, AppError> {
    // Accepted for consistency with every Spacecraft CLI; none applies here.
    let _ = (cli.absolute_time, cli.dry_run, cli.yes, cli.force);

    let term = TermEnv::from_process();
    let overrides = Overrides::resolve(
        std::env::var("SPACECRAFT_TERM_PROTOCOLS").ok().as_deref(),
        cli.term_protocols.as_deref(),
    )
    .map_err(|m| AppError::usage(m, "gantry describe"))?;

    if cli.version {
        return print_version(cli).map(|()| Exit::Done);
    }
    if let Err(message) = init_logging(cli.log.as_ref()) {
        reporter.emit(Severity::Warn, "CONFIG_WARNING", &message, None);
    }
    let (cfg, cfg_warning) = Config::load(&cli.config);
    let cfg_warning: Vec<String> = cfg_warning.into_iter().collect();

    if let Some(Sub::Saver {
        verb: SaverVerb::Run(args),
    }) = &cli.command
    {
        for w in &cfg_warning {
            reporter.emit(Severity::Warn, "CONFIG_WARNING", w, None);
        }
        let ui = TuiSetup {
            term: &term,
            overrides,
            probe_timeout: cfg.terminal.probe_timeout,
            reporter,
            test: false,
        };
        return run_saver(cli, args, agent, &cfg, &ui);
    }
    if let Some(sub) = &cli.command {
        for w in &cfg_warning {
            reporter.emit(Severity::Warn, "CONFIG_WARNING", w, None);
        }
        let format = output::resolve_format(cli.json, cli.format.as_deref(), agent, stdout_tty)?;
        let report = introspect::RunReport {
            profile: output::profile_from_process(),
            output_format: match format {
                Format::Text => "text",
                Format::Json => "json",
                Format::Jsonl => "jsonl",
                Format::Csv => "csv",
            },
            color: reporter.color,
            tui_allowed: !agent,
            overrides,
            term,
        };
        run_subcommand(sub, cli, &cfg, format, stdout_tty, &report)?;
        return Ok(Exit::Done);
    }

    run_greeter(cli, reporter, agent, &cfg, &cfg_warning, &term, overrides)
}

fn print_version(cli: &Cli) -> Result<(), AppError> {
    let mut out = io::stdout().lock();
    if cli.json || cli.format.as_deref() == Some("json") {
        let doc = json!({
            "tool": output::TOOL,
            "version": env!("CARGO_PKG_VERSION"),
            "maintainer": output::MAINTAINER,
            "website": output::WEBSITE,
            "license": "GPL-3.0-or-later",
        });
        writeln!(out, "{doc}")?;
    } else {
        writeln!(out, "gantry {LONG_VERSION}")?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "linear setup of one run; splitting would only pass state around"
)]
fn run_greeter(
    cli: &Cli,
    reporter: &Reporter,
    agent: bool,
    cfg: &Config,
    cfg_warning: &[String],
    term: &TermEnv,
    overrides: Overrides,
) -> Result<Exit, AppError> {
    let (accessible, a11y_source) = resolve_accessible(cli, cfg);
    let registry = Registry::embedded()?;
    let inputs = ThemeInputs::from_system(cli.theme.clone(), cfg.theme.name.clone(), accessible);
    let mode = ColorMode::detect();
    if cli.verbose {
        let r = theme::resolve(&registry, &inputs);
        reporter.emit(
            Severity::Info,
            "THEME_RESOLVED",
            &format!(
                "theme `{}` (base `{}` from {}, overlay {}), colour mode {mode:?}",
                r.slug, r.base, r.base_source, r.overlay
            ),
            None,
        );
        reporter.emit(
            Severity::Info,
            "ACCESSIBLE_MODE",
            &format!("accessible mode {accessible} (decided by {a11y_source:?})"),
            None,
        );
    }

    // An agent must never be trapped in a redraw loop (CLI Standard §5).
    let mut go_linear = accessible;
    if agent && !accessible {
        reporter.emit(
            Severity::Warn,
            "TUI_FALLBACK",
            "full-screen interface unavailable while an agent is driving; using accessible linear mode",
            Some("gantry session list --json"),
        );
        go_linear = true;
    }
    if go_linear && !io::stdin().is_terminal() {
        return Err(AppError::new(
            ErrorCode::NotATty,
            "the greeter needs a terminal on standard input",
            "gantry session list --json",
        ));
    }

    let (keymap, key_warnings) = keys::Keymap::new(&cfg.keys);
    let sessions = sessions::discover(&cfg.general.default_session, &cfg.session_dirs);
    let users = sessions::users();
    let state = if cfg.general.remember && !cli.test {
        state::State::load(&cfg.general.cache_file)
    } else {
        state::State::default()
    };

    // `--test-fingerprint`: a simulated reader with pam_fprintd's real timing
    // (the module's 10 s window); F9/F10 stand in for touching it.
    let (touch_tx, touch_rx) = if cli.test_fingerprint {
        let (tx, rx) = mpsc::channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let backend: Box<dyn auth::Backend> = if cli.test {
        Box::new(auth::Mock::new(
            cli.test_fingerprint,
            Duration::from_secs(10),
            touch_rx,
        ))
    } else {
        Box::new(auth::Greetd::connect().map_err(|e| {
            AppError::new(
                ErrorCode::GreetdUnavailable,
                output::sanitize(&format!("{e:#}")),
                "gantry --test",
            )
        })?)
    };
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let worker = auth::spawn(backend, cmd_rx, ev_tx)?;

    let mut exit = Exit::Done;
    if !go_linear {
        let mut app = App::new(AppInit {
            cfg: cfg.clone(),
            keymap,
            registry,
            theme_inputs: inputs,
            mode,
            sessions: sessions.clone(),
            users,
            state: state.clone(),
            commands: cmd_tx.clone(),
            test_mode: cli.test,
            screensaver: cli.screensaver,
            now: Instant::now(),
            touches: touch_tx,
        });
        if let Some(w) = cfg_warning.iter().chain(&key_warnings).next() {
            app.status = Some((Level::Warn, w.clone()));
        }
        let ui = TuiSetup {
            term,
            overrides,
            probe_timeout: cfg.terminal.probe_timeout,
            reporter,
            test: cli.test,
        };
        match run_tui(&mut app, &ev_rx, &ui)? {
            TuiEnd::Quit => {}
            TuiEnd::Linear => go_linear = true,
            TuiEnd::Signal(n) => exit = Exit::Signal(n),
        }
    }
    if go_linear {
        for w in cfg_warning.iter().chain(&key_warnings) {
            reporter.emit(Severity::Warn, "CONFIG_WARNING", w, None);
        }
        let default_user = state.user.as_deref().filter(|_| cfg.general.remember);
        linear::run(cfg, &sessions, default_user, &cmd_tx, &ev_rx, cli.test)?;
    }
    drop(cmd_tx);
    let _ = worker.join();
    Ok(exit)
}

fn run_subcommand(
    sub: &Sub,
    cli: &Cli,
    cfg: &Config,
    format: Format,
    stdout_tty: bool,
    report: &introspect::RunReport,
) -> Result<(), AppError> {
    let text = match sub {
        Sub::Session { verb: Verb::List } | Sub::Sessions => {
            let list = sessions::discover(&cfg.general.default_session, &cfg.session_dirs);
            let records = list
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?;
            list_output(
                records,
                &introspect::SESSION_FIELDS,
                "session list",
                cli,
                format,
                stdout_tty,
            )?
        }
        Sub::User { verb: Verb::List } | Sub::Users => {
            let list = sessions::users();
            let records = list
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?;
            list_output(
                records,
                &introspect::USER_FIELDS,
                "user list",
                cli,
                format,
                stdout_tty,
            )?
        }
        Sub::Schema { words } => {
            let doc = introspect::schema(words, cli.format.as_deref())?;
            json_document(&doc, stdout_tty)?
        }
        Sub::Describe => json_document(&introspect::describe(report), stdout_tty)?,
        Sub::Saver { .. } => unreachable!("`saver run` is dispatched before the data commands"),
    };
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        // A closed pipe (`| head`) is the reader's choice, not a failure.
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

fn json_document(doc: &Value, pretty: bool) -> Result<String, AppError> {
    let mut s = if pretty {
        serde_json::to_string_pretty(doc)?
    } else {
        serde_json::to_string(doc)?
    };
    s.push('\n');
    Ok(s)
}

fn list_output(
    mut records: Vec<Value>,
    allowed: &[&str],
    noun_verb: &str,
    cli: &Cli,
    format: Format,
    stdout_tty: bool,
) -> Result<String, AppError> {
    let columns: Vec<&str> = if cli.fields.is_empty() {
        allowed.to_vec()
    } else {
        output::select_fields(&mut records, &cli.fields, allowed, noun_verb)?;
        cli.fields.iter().map(String::as_str).collect()
    };
    let command = format!("gantry {noun_verb}");
    output::render_list(
        format,
        records,
        &Listing {
            command: &command,
            columns: &columns,
            pretty: stdout_tty && format == Format::Json,
            print0: cli.print0,
        },
    )
}

/// Loads or resets the VT palette; a no-op outside the Linux console.
fn write_palette(app: &App) -> io::Result<()> {
    let mut out = io::stdout().lock();
    match &app.styles.vt_slots {
        Some(slots) => write!(out, "{}", theme::vt_palette_sequence(slots))?,
        None if app.styles.mode == ColorMode::LinuxVt => {
            write!(out, "{}", theme::VT_PALETTE_RESET)?;
        }
        None => {}
    }
    out.flush()
}

fn reset_palette(mode: ColorMode) {
    if mode == ColorMode::LinuxVt {
        let mut out = io::stdout().lock();
        let _ = write!(out, "{}", theme::VT_PALETTE_RESET);
        let _ = out.flush();
    }
}

/// Restores the terminal however the UI exits: normal return, an `?`
/// error, or (through the panic hook) a panic. Order is the reverse of
/// setup: terminal protocols, then the kernel palette, then raw mode and
/// the alternate screen.
struct TuiGuard {
    mode: ColorMode,
}

impl TuiGuard {
    fn enter(mode: ColorMode, active: &Active) -> io::Result<(Self, ratatui::DefaultTerminal)> {
        let terminal = ratatui::try_init()?;
        // The keyboard stack is per screen: push after entering the alternate one.
        if active.keyboard.is_on() {
            termproto::push_keyboard();
        }
        // ratatui's hook restores raw mode; chain one that undoes the rest first.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            termproto::restore();
            reset_palette(mode);
            previous(info);
        }));
        Ok((Self { mode }, terminal))
    }
}

impl Drop for TuiGuard {
    fn drop(&mut self) {
        termproto::restore();
        reset_palette(self.mode);
        ratatui::restore();
    }
}

/// Puts the original console font back however the UI exits. Release builds
/// abort on panic, so the panic hook restores it too.
struct FontGuard {
    loaded: vtfont::Loaded,
    /// A test-mode directory to remove afterwards.
    scratch: Option<std::path::PathBuf>,
}

impl FontGuard {
    fn new(loaded: vtfont::Loaded, scratch: Option<std::path::PathBuf>) -> Self {
        let for_hook = loaded.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = for_hook.restore();
            previous(info);
        }));
        Self { loaded, scratch }
    }
}

impl Drop for FontGuard {
    fn drop(&mut self) {
        match self.loaded.restore() {
            Ok(()) => {
                if let Some(dir) = &self.scratch {
                    let _ = std::fs::remove_dir(dir);
                }
            }
            Err(e) => tracing::warn!("could not restore the console font: {e:#}"),
        }
    }
}

/// Where the console font is saved while Gantry runs: next to the cache file,
/// or (in test mode, as an ordinary user) a private runtime directory.
fn font_dir(cfg: &Config, test: bool) -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    if !test && let Some(dir) = cfg.general.cache_file.parent() {
        return Ok(dir.to_owned());
    }
    let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, Into::into);
    let dir = base.join(format!("gantry-{}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// How long Gantry keeps trying to load the katakana console font.
///
/// Under a quiet boot the kernel defers the framebuffer console's takeover
/// until something is printed, so a greeter that starts on a fresh VT finds
/// it still on the dummy console, which has no font at all: `setfont` fails
/// with ENOSYS ("Function not implemented"). The first frame Gantry draws
/// triggers the takeover, which then runs from a kernel work queue, so the
/// font is loaded after that frame and retried until the console is ready.
const FONT_WINDOW: Duration = Duration::from_secs(3);
/// Pause between font attempts.
const FONT_RETRY: Duration = Duration::from_millis(200);

/// Loading the katakana console font, which waits until the first frame.
struct FontLoader {
    /// When to try next; `None` once loaded, failed for good, or not wanted.
    next: Option<Instant>,
    /// When to stop retrying.
    deadline: Instant,
    /// Where the font is saved, made once and kept across attempts.
    dir: Option<std::path::PathBuf>,
}

impl FontLoader {
    /// Wants the font only when asked for and on the Linux console.
    fn new(app: &App, now: Instant) -> Self {
        let wanted = app.cfg.general.console_font && app.styles.mode == ColorMode::LinuxVt;
        Self {
            next: wanted.then_some(now),
            deadline: now + FONT_WINDOW,
            dir: None,
        }
    }

    /// Tries once when due. Failure only costs the katakana: the rain falls
    /// back to digits, and the reason goes on screen once retrying is over.
    fn poll(&mut self, app: &mut App, test: bool, now: Instant) -> Option<FontGuard> {
        if self.next.is_none_or(|due| now < due) {
            return None;
        }
        let dir = match &self.dir {
            Some(dir) => Ok(dir.clone()),
            None => font_dir(&app.cfg, test).inspect(|dir| self.dir = Some(dir.clone())),
        };
        let loaded = dir
            .map_err(anyhow::Error::from)
            .and_then(|dir| vtfont::load(&app.cfg.general.setfont, &dir));
        match loaded {
            Ok(l) => {
                self.next = None;
                app.vt_kana = true;
                Some(FontGuard::new(l, self.dir.take().filter(|_| test)))
            }
            // A font with no room will not get any; anything else may be the
            // console not taken over yet.
            Err(e) if e.downcast_ref::<vtfont::PsfError>().is_none() && now < self.deadline => {
                tracing::debug!("katakana console font not loaded yet: {e:#}");
                self.next = Some(now + FONT_RETRY);
                None
            }
            Err(e) => {
                self.next = None;
                if let Some(dir) = self.dir.take().filter(|_| test) {
                    let _ = std::fs::remove_dir(dir);
                }
                tracing::warn!("katakana console font not loaded: {e:#}");
                if app.status.is_none() {
                    // No log file unless --log is given, so the reason goes on screen.
                    app.status = Some((Level::Warn, format!("Katakana font not loaded: {e}")));
                }
                None
            }
        }
    }
}

/// What the full-screen interface needs to negotiate with the terminal.
struct TuiSetup<'a> {
    term: &'a TermEnv,
    overrides: Overrides,
    probe_timeout: Duration,
    reporter: &'a Reporter,
    /// Run against the simulated greetd.
    test: bool,
}

/// How the full-screen interface ended.
enum TuiEnd {
    Quit,
    Linear,
    Signal(i32),
}

/// Registers SIGTERM and SIGINT so they unwind through the guards instead of
/// killing the process mid-frame; in raw mode Ctrl-C is a key, so SIGINT only
/// arrives from `kill`. The value is the signal number, 0 until one comes.
///
/// SIGHUP depends on where Gantry runs. On the Linux console it is one more
/// flag, so the console font and palette are put back on the way out. In a
/// terminal emulator it means the emulator has gone (a screensaver window
/// stopped by its idle daemon, a kiosk terminal killed), and then the loop
/// would never see a flag: on a hung-up terminal crossterm's poll reads end of
/// file forever, at full CPU, and never returns. A thread waits for it
/// instead, undoes the terminal modes (harmless when nothing is listening)
/// and exits with 128 + SIGHUP.
fn watch_signals(mode: ColorMode) -> io::Result<Arc<AtomicUsize>> {
    let signalled = Arc::new(AtomicUsize::new(0));
    let mut flagged = vec![signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT];
    if mode == ColorMode::LinuxVt {
        flagged.push(signal_hook::consts::SIGHUP);
    } else {
        let mut hangup = signal_hook::iterator::Signals::new([signal_hook::consts::SIGHUP])?;
        std::thread::Builder::new()
            .name("hangup".into())
            .spawn(move || {
                if hangup.forever().next().is_some() {
                    // Not ratatui::restore: it reports a failure with
                    // eprintln!, which panics (and aborts) when stderr is
                    // the dead terminal. Every step here ignores errors.
                    termproto::restore();
                    let _ = ratatui::crossterm::terminal::disable_raw_mode();
                    let _ = ratatui::crossterm::execute!(
                        io::stdout(),
                        ratatui::crossterm::terminal::LeaveAlternateScreen,
                        ratatui::crossterm::cursor::Show
                    );
                    std::process::exit(128 + signal_hook::consts::SIGHUP);
                }
            })?;
    }
    for sig in flagged {
        let value = usize::try_from(sig).unwrap_or(1);
        signal_hook::flag::register_usize(sig, Arc::clone(&signalled), value)?;
    }
    Ok(signalled)
}

/// `saver run`: the greeter's screensaver with no greetd behind it, until a
/// key, a click, a mouse move or a signal. A desktop's idle hook starts it
/// and kills it on activity; a screen locker (xsecurelock) runs it behind
/// its own input grab, so it never sees the password.
fn run_saver(
    cli: &Cli,
    args: &SaverArgs,
    agent: bool,
    cfg: &Config,
    setup: &TuiSetup<'_>,
) -> Result<Exit, AppError> {
    let mut cfg = cfg.clone();
    if let Some(name) = &args.effect {
        cfg.general.effect = name.parse().map_err(|e: fx::ParseFxError| {
            AppError::usage(
                output::sanitize(&format!(
                    "{e}; choose fire, matrix, starfield, plasma or none"
                )),
                "gantry saver run --effect starfield",
            )
        })?;
    }
    // An agent must never be trapped in a redraw loop (CLI Standard §5), and
    // a screensaver has no linear form to fall back to.
    if agent {
        return Err(AppError::new(
            ErrorCode::NotATty,
            "the screensaver is full-screen and does not run while an agent is driving",
            "gantry describe",
        ));
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(AppError::new(
            ErrorCode::NotATty,
            "the screensaver needs a terminal on standard input and output",
            "gantry saver run --help",
        ));
    }
    // Accessible mode means reduced motion here (§18): the same screen, still.
    let (accessible, _source) = resolve_accessible(cli, &cfg);
    if args.still || accessible {
        cfg.general.animations = false;
    }
    let inputs = ThemeInputs::from_system(args.theme.clone(), cfg.theme.name.clone(), accessible);
    let (keymap, _warnings) = keys::Keymap::new(&cfg.keys);
    // No auth worker: the receiver only keeps the channel open.
    let (commands, _commands_rx) = mpsc::channel();
    let mut app = App::new(AppInit {
        cfg,
        keymap,
        registry: Registry::embedded()?,
        theme_inputs: inputs,
        mode: ColorMode::detect(),
        sessions: Vec::new(),
        users: Vec::new(),
        state: state::State::default(),
        commands,
        test_mode: false,
        screensaver: true,
        now: Instant::now(),
        touches: None,
    });

    let mode = app.styles.mode;
    let signalled = watch_signals(mode)?;
    let active = termproto::negotiate(setup.term, setup.overrides, setup.probe_timeout);
    setup
        .reporter
        .emit(Severity::Info, "TERM_PROTOCOLS", &active.summary(), None);
    write_palette(&app)?;
    let (_guard, mut terminal) =
        TuiGuard::enter(mode, &active).inspect_err(|_failed| reset_palette(mode))?;
    // Mouse reporting passes the same gate as every other protocol, so the
    // Linux console (TERM=linux) wakes on keys only.
    if setup.term.gate().is_none() {
        termproto::capture_mouse();
    }
    let frame = Duration::from_millis(1000 / args.fps);
    let slow = Duration::from_millis(500);
    let mut next = Instant::now();
    loop {
        let signal = signalled.load(Ordering::Relaxed);
        if signal != 0 {
            return Ok(Exit::Signal(i32::try_from(signal).unwrap_or(15)));
        }
        let now = Instant::now();
        if now >= next {
            let size = terminal.size()?;
            app.on_tick(
                now,
                ratatui::layout::Rect::new(0, 0, size.width, size.height),
            );
            terminal.draw(|f| ui::draw(f, &app))?;
            next = now + if app.is_animating() { frame } else { slow };
        }
        if event::poll(next.saturating_duration_since(Instant::now()))? {
            match event::read()? {
                TermEvent::Key(k) if k.kind == KeyEventKind::Release => {}
                TermEvent::Key(_) | TermEvent::Mouse(_) => return Ok(Exit::Done),
                _ => next = Instant::now(),
            }
        }
    }
}

/// Runs the full-screen UI.
fn run_tui(
    app: &mut App,
    events: &mpsc::Receiver<auth::Event>,
    setup: &TuiSetup<'_>,
) -> Result<TuiEnd, AppError> {
    let test = setup.test;
    let signalled = watch_signals(app.styles.mode)?;

    // Declared before the terminal guard, so it drops (restores) after it.
    let mut _font: Option<FontGuard> = None;
    let mut font_loader = FontLoader::new(app, Instant::now());
    // The probe runs on the main screen, before the palette and the alternate screen.
    let active = termproto::negotiate(setup.term, setup.overrides, setup.probe_timeout);
    setup
        .reporter
        .emit(Severity::Info, "TERM_PROTOCOLS", &active.summary(), None);
    // The palette goes in before the terminal's first clear, so that clear
    // already paints Gantry's canvas. Fairing leaves the console on the same
    // canvas at the greetd handoff (its `--handoff-console`), so the screen
    // goes from the splash to the login box with no black frame between.
    let mode = app.styles.mode;
    write_palette(app)?;
    let (_guard, mut terminal) =
        TuiGuard::enter(mode, &active).inspect_err(|_failed| reset_palette(mode))?;
    let frame = Duration::from_millis(1000 / app::FPS);
    let slow = Duration::from_millis(500);
    let mut next = Instant::now();
    loop {
        let signal = signalled.load(Ordering::Relaxed);
        if signal != 0 {
            return Ok(TuiEnd::Signal(i32::try_from(signal).unwrap_or(15)));
        }
        let now = Instant::now();
        if now >= next {
            let size = terminal.size()?;
            app.on_tick(
                now,
                ratatui::layout::Rect::new(0, 0, size.width, size.height),
            );
            drain(app, events);
            if app.quit {
                return Ok(TuiEnd::Quit);
            }
            if active.progress.is_on() {
                // Taskbar progress is decorative; the screen already says "Checking".
                termproto::set_busy(matches!(
                    app.phase,
                    Phase::Waiting | Phase::Checking | Phase::Starting
                ));
            }
            terminal.draw(|f| ui::draw(f, app))?;
            if let Some(guard) = font_loader.poll(app, test, Instant::now()) {
                _font = Some(guard);
            }
            // Full rate only while something moves; a still screen wakes twice a second.
            next = now + if app.is_animating() { frame } else { slow };
        }
        if event::poll(next.saturating_duration_since(Instant::now()))? {
            match event::read()? {
                TermEvent::Key(k) if k.kind == KeyEventKind::Release => {}
                TermEvent::Key(k)
                    if app.test_mode
                        && k.code == KeyCode::Char('c')
                        && k.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    return Ok(TuiEnd::Quit);
                }
                TermEvent::Key(k) => {
                    // Apply any prompt that arrived since the last frame, so the
                    // first keys of a fast-typed password land in the right field.
                    drain(app, events);
                    let fx = app.on_key(k, Instant::now());
                    if fx.reload_palette {
                        write_palette(app)?;
                    }
                    if fx.go_linear {
                        return Ok(TuiEnd::Linear);
                    }
                    if let Some(cmd) = fx.power {
                        run_power(app, &cmd);
                    }
                    next = Instant::now();
                }
                _ => next = Instant::now(),
            }
        }
    }
}

fn drain(app: &mut App, events: &mpsc::Receiver<auth::Event>) {
    while let Ok(ev) = events.try_recv() {
        app.on_auth(ev);
    }
}

/// Runs a power command without leaving raw mode, so keys typed meanwhile
/// cannot signal Gantry or echo onto the console.
fn run_power(app: &mut App, cmd: &[String]) {
    let Some((bin, args)) = cmd.split_first() else {
        return;
    };
    let status = std::process::Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let line = cmd.join(" ");
    app.status = Some(match status {
        Ok(s) if s.success() => (Level::Info, format!("Ran {line}")),
        Ok(s) => (Level::Error, format!("{line} exited with {s}")),
        Err(e) => (Level::Error, format!("{line}: {e}")),
    });
}
