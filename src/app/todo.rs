//! Interactive todo list (OpenCode-style, but inside ParsRust):
//! - `parsrust todo`  : interactive terminal UI (j/k, Space, a, d, q), persisted as JSON.
//! - Client window    : right sidebar with clickable checkboxes (same data file).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

pub const DEFAULT_TODO_FILE: &str = ".parsrust/todos.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TodoItem {
    pub id: u32,
    pub title: String,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TodoList {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub items: Vec<TodoItem>,
}

fn default_schema_version() -> u32 {
    1
}

impl Default for TodoList {
    fn default() -> Self {
        Self { schema_version: 1, items: Vec::new() }
    }
}

impl TodoList {
    pub fn seeded() -> Self {
        let titles = [
            "Host-Client Verbindung testen",
            "Interaktive Todo-Sidebar rechts",
            "Audio-Streaming (Opus) aufnehmen",
            "Hardware-Encoding NVENC/AMF/QSV",
            "Gamepad-Durchleitung (ViGEm)",
            "Verschluesselte Verbindung (TLS/Noise)",
            "Auto-Erkennung im LAN (mDNS)",
            "Relative Maus fuer FPS-Spiele",
            "Adaptive Bitrate + FEC",
        ];
        Self {
            schema_version: 1,
            items: titles
                .iter()
                .enumerate()
                .map(|(i, t)| TodoItem { id: i as u32 + 1, title: t.to_string(), done: i == 0 })
                .collect(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("todo file {}", path.display()))?;
            let list: TodoList = serde_json::from_str(&text).context("todo file is not valid JSON")?;
            Ok(list)
        } else {
            Ok(Self::seeded())
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        // Unique temp name: terminal UI and client sidebar are separate
        // processes sharing this file and must not collide on rename.
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path).context("writing todo file")?;
        Ok(())
    }

    pub fn add(&mut self, title: impl Into<String>) -> u32 {
        let id = self.items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        self.items.push(TodoItem { id, title: title.into(), done: false });
        id
    }

    pub fn toggle(&mut self, id: u32) -> bool {
        match self.items.iter_mut().find(|i| i.id == id) {
            Some(item) => {
                item.done = !item.done;
                true
            }
            None => false,
        }
    }

    pub fn toggle_index(&mut self, idx: usize) -> bool {
        match self.items.get(idx) {
            Some(item) => {
                let id = item.id;
                self.toggle(id)
            }
            None => false,
        }
    }

    pub fn remove_index(&mut self, idx: usize) -> bool {
        if idx < self.items.len() {
            self.items.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn done_count(&self) -> usize {
        self.items.iter().filter(|i| i.done).count()
    }

    /// Markdown export of TODO.md (right-panel mirror). Used by `parsrust todo --export` later.
    #[allow(dead_code)]
    pub fn render_markdown(&self) -> String {
        let mut out = String::from("# ParsRust Todo\n\n");
        for item in &self.items {
            out.push_str(&format!("- [{}] {}\n", if item.done { "x" } else { " " }, item.title));
        }
        out
    }

    pub fn render_lines(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|i| format!("{} {}", if i.done { "[x]" } else { "[ ]" }, i.title))
            .collect()
    }
}

/// One terminal line: `> [x] 1. Titel` (dimmed when done).
/// Regression: id and title used to be concatenated without a separator.
pub fn format_todo_line(selected: bool, item: &TodoItem) -> String {
    let marker = if selected { ">" } else { " " };
    let mark = if item.done { "[x]" } else { "[ ]" };
    let style = if item.done { "\x1b[2m" } else { "" };
    let reset = if item.done { "\x1b[0m" } else { "" };
    format!("{marker} {mark} {style}{}. {}{reset}", item.id, item.title)
}

pub fn resolve_path(arg: Option<&str>) -> PathBuf {
    if let Some(p) = arg {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(p) = std::env::var("PARSRUST_TODO_FILE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    // Canonical store (Advisor): %APPDATA%\ParsRust\todos.json on Windows,
    // $XDG_CONFIG_HOME/parsrust/todos.json elsewhere, repo-local fallback.
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("ParsRust").join("todos.json");
    }
    #[cfg(not(windows))]
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("parsrust").join("todos.json");
    }
    PathBuf::from(DEFAULT_TODO_FILE)
}

/// Entry point for `parsrust todo`.
pub fn run_todo(file: Option<&str>) -> Result<()> {
    let path = resolve_path(file);
    let mut list = TodoList::load(&path)?;
    if std::io::stdin().is_terminal() {
        run_interactive(&mut list, &path)
    } else {
        run_pipe(&mut list, &path)
    }
}

fn run_pipe(list: &mut TodoList, path: &Path) -> Result<()> {
    use std::io::BufRead;
    println!("ParsRust Todo ({}): Befehle: list | add <text> | toggle <nr> | del <nr> | quit", path.display());
    for (i, line) in list.render_lines().iter().enumerate() {
        println!("{}. {}", i + 1, line);
    }
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, ' ');
        match parts.next().unwrap_or("") {
            "quit" | "q" | "exit" => break,
            "list" | "l" => {
                for (i, l) in list.render_lines().iter().enumerate() {
                    println!("{}. {}", i + 1, l);
                }
            }
            "add" | "a" => {
                let title = parts.next().unwrap_or("").trim();
                if !title.is_empty() {
                    list.add(title);
                    list.save(path)?;
                    println!("ok: hinzugefuegt");
                }
            }
            "toggle" | "done" => {
                if let Ok(n) = parts.next().unwrap_or("").trim().parse::<usize>() {
                    if n >= 1 && list.toggle_index(n - 1) {
                        list.save(path)?;
                        println!("ok");
                    }
                }
            }
            "del" | "d" => {
                if let Ok(n) = parts.next().unwrap_or("").trim().parse::<usize>() {
                    if n >= 1 && list.remove_index(n - 1) {
                        list.save(path)?;
                        println!("ok");
                    }
                }
            }
            other => println!("unbekannt: {other} (list/add/toggle/del/quit)"),
        }
    }
    list.save(path)?;
    Ok(())
}

fn run_interactive(list: &mut TodoList, path: &Path) -> Result<()> {
    use crossterm::{
        cursor,
        event::{self, Event, KeyCode, KeyEventKind},
        execute,
        terminal::{self, ClearType},
    };
    let mut out = std::io::stdout();
    terminal::enable_raw_mode()?;
    let result = (|| {
        let mut selected = 0usize;
        let mut inserting: Option<String> = None;
        loop {
            // Draw.
            execute!(out, cursor::MoveTo(0, 0), terminal::Clear(ClearType::All))?;
            let done = list.done_count();
            let total = list.items.len();
            writeln!(out, "ParsRust Todo  [{done}/{total} erledigt]   ({})", path.display())?;
            writeln!(out, "j/k bewegen | Space togglen | a neu | d loeschen | q beenden")?;
            writeln!(out, "----------------------------------------------------------------")?;
            if list.items.is_empty() {
                writeln!(out, "  (leer - mit 'a' einen Eintrag anlegen)")?;
            }
            for (i, item) in list.items.iter().enumerate() {
                writeln!(out, "{}", format_todo_line(i == selected, item))?;
            }
            if let Some(text) = &inserting {
                writeln!(out, "----------------------------------------------------------------")?;
                writeln!(out, "Neu: {text}_   (Enter speichern, Esc abbrechen)")?;
            }
            out.flush()?;

            let Event::Key(key) = event::read()? else { continue };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if let Some(buf) = &mut inserting {
                match key.code {
                    KeyCode::Enter => {
                        let title = buf.trim().to_string();
                        if !title.is_empty() {
                            list.add(title);
                            selected = list.items.len().saturating_sub(1);
                            list.save(path)?;
                        }
                        inserting = None;
                    }
                    KeyCode::Esc => inserting = None,
                    KeyCode::Backspace => {
                        buf.pop();
                    }
                    KeyCode::Char(c) => buf.push(c),
                    _ => {}
                }
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('j') | KeyCode::Down => {
                    if selected + 1 < list.items.len() {
                        selected += 1;
                    }
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                }
                KeyCode::Char(' ') => {
                    if list.toggle_index(selected) {
                        list.save(path)?;
                    }
                }
                KeyCode::Char('a') => inserting = Some(String::new()),
                KeyCode::Char('d') => {
                    if list.remove_index(selected) {
                        selected = selected.min(list.items.len().saturating_sub(1));
                        list.save(path)?;
                    }
                }
                _ => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    })();
    terminal::disable_raw_mode()?;
    execute!(out, cursor::MoveTo(0, 0), terminal::Clear(ClearType::All))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_line_has_separators() {
        // Regression (GUI screenshot): id was glued to the title ("2Interaktive").
        let item = TodoItem { id: 2, title: "Interaktive Todo-Sidebar rechts".into(), done: false };
        assert_eq!(format_todo_line(true, &item), "> [ ] 2. Interaktive Todo-Sidebar rechts");
        let done = TodoItem { done: true, ..item.clone() };
        let line = format_todo_line(false, &done);
        assert!(line.contains("[x]") && line.contains("2. Interaktive"), "{line}");
    }

    #[test]
    fn add_toggle_remove_persist() {
        let mut list = TodoList::default();
        list.add("erster");
        list.add("zweiter");
        assert!(list.toggle_index(0));
        assert!(list.items[0].done);
        assert!(list.toggle_index(0));
        assert!(!list.items[0].done);
        assert!(list.remove_index(1));
        assert_eq!(list.items.len(), 1);
        let dir = std::env::temp_dir().join("parsrust-todo-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("todos.json");
        list.save(&path).unwrap();
        let loaded = TodoList::load(&path).unwrap();
        assert_eq!(loaded, list);
        let _ = std::fs::remove_file(path);
    }
}
