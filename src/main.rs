use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Read};
use std::path::PathBuf;
use std::process;

// ANSI Colors
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const MAGENTA: &str = "\x1b[35m";
const BLUE: &str = "\x1b[34m";
const RESET: &str = "\x1b[0m";

// JSON Schema structs matching Claude Code's status hook output

#[derive(Debug, Deserialize)]
struct StatusInput {
    model: Option<Model>,
    workspace: Option<Workspace>,
    cost: Option<Cost>,
    context_window: Option<ContextWindow>,
}

#[derive(Debug, Deserialize)]
struct Model {
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Workspace {
    current_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Cost {
    total_cost_usd: Option<f64>,
    total_duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ContextWindow {
    total_input_tokens: Option<u64>,
    total_output_tokens: Option<u64>,
    context_window_size: Option<u64>,
    used_percentage: Option<f64>,
    current_usage: Option<CurrentUsage>,
}

#[derive(Debug, Deserialize)]
struct CurrentUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

// State persistence for detecting context clears

#[derive(Debug, Serialize, Deserialize)]
struct State {
    previous_used_percentage: f64,
    cost_offset: f64,
    duration_offset: u64,
}

impl Default for State {
    fn default() -> Self {
        State {
            previous_used_percentage: 0.0,
            cost_offset: 0.0,
            duration_offset: 0,
        }
    }
}

fn state_file_path(workspace_dir: Option<&str>) -> PathBuf {
    let key = workspace_dir.unwrap_or("__no_workspace__");
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let hash = hasher.finish();
    PathBuf::from(format!("/tmp/claude_status_{:x}.json", hash))
}

fn load_state(path: &PathBuf) -> State {
    fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok())
        .unwrap_or_default()
}

fn save_state(path: &PathBuf, state: &State) {
    if let Ok(json) = serde_json::to_string(state) {
        let _ = fs::write(path, json);
    }
}

fn detect_context_clear(previous: f64, current: f64) -> bool {
    previous > 30.0 && (previous - current) > 30.0
}

// Formatting functions

fn format_duration(ms: u64) -> String {
    if ms >= 3600000 {
        format!("{}h{}m", ms / 3600000, (ms % 3600000) / 60000)
    } else if ms >= 60000 {
        format!("{}m{}s", ms / 60000, (ms % 60000) / 1000)
    } else {
        format!("{}s", ms / 1000)
    }
}

fn format_tokens(count: u64) -> String {
    format!("{}k", count / 1000)
}

fn format_cost(usd: f64) -> String {
    format!("{:.4}", usd)
}

fn format_directory(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if path.starts_with(&home) => path.replacen(&home, "🏠", 1),
        _ => path.to_string(),
    }
}

// Context color based on usage percentage
fn context_color(percent: f64) -> &'static str {
    if percent < 50.0 {
        GREEN
    } else if percent < 80.0 {
        YELLOW
    } else {
        RED
    }
}

// Git branch detection using git2
// Returns Some(branch_name) if in a git repo, None if not in a repo
fn get_git_branch(workspace_dir: Option<&str>) -> Option<String> {
    let path = workspace_dir.unwrap_or(".");
    let repo = git2::Repository::discover(path).ok()?;
    // We're in a repo - try to get branch name, fallback to "?" if we can't
    let branch = repo
        .head()
        .ok()
        .and_then(|head| head.shorthand().map(|s| s.to_string()))
        .unwrap_or_else(|| "?".to_string());
    Some(branch)
}

fn main() {
    let mut input_str = String::new();
    if let Err(e) = io::stdin().read_to_string(&mut input_str) {
        eprintln!("Failed to read stdin: {}", e);
        process::exit(1);
    }

    let input: StatusInput = match serde_json::from_str(&input_str) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("JSON parse error: {}", e);
            process::exit(1);
        }
    };

    // Extract values with "?" fallback for missing fields
    let model_name = input
        .model
        .as_ref()
        .and_then(|m| m.display_name.as_ref())
        .map(|s| s.as_str())
        .unwrap_or("?");

    let workspace_dir = input
        .workspace
        .as_ref()
        .and_then(|w| w.current_dir.as_ref())
        .map(|s| s.as_str());

    let current_dir = workspace_dir
        .map(format_directory)
        .unwrap_or_else(|| "?".to_string());

    let raw_cost = input.cost.as_ref().and_then(|c| c.total_cost_usd);
    let raw_duration = input.cost.as_ref().and_then(|c| c.total_duration_ms);

    let total_in = input
        .context_window
        .as_ref()
        .and_then(|c| c.total_input_tokens)
        .map(format_tokens)
        .unwrap_or_else(|| "?".to_string());

    let total_out = input
        .context_window
        .as_ref()
        .and_then(|c| c.total_output_tokens)
        .map(format_tokens)
        .unwrap_or_else(|| "?".to_string());

    let context_size = input
        .context_window
        .as_ref()
        .and_then(|c| c.context_window_size);

    let used_percent = input
        .context_window
        .as_ref()
        .and_then(|c| c.used_percentage);

    // State management for context clear detection
    let state_path = state_file_path(workspace_dir);
    let mut state = load_state(&state_path);

    let current_used = used_percent.unwrap_or(0.0);
    if detect_context_clear(state.previous_used_percentage, current_used) {
        // Context was cleared — snapshot current totals as new offsets
        state.cost_offset = raw_cost.unwrap_or(0.0);
        state.duration_offset = raw_duration.unwrap_or(0);
    }

    // Handle new session: if raw values are less than offsets, reset
    if raw_cost.unwrap_or(0.0) < state.cost_offset {
        state.cost_offset = 0.0;
    }
    if raw_duration.unwrap_or(0) < state.duration_offset {
        state.duration_offset = 0;
    }

    let cost = raw_cost
        .map(|c| format_cost((c - state.cost_offset).max(0.0)))
        .unwrap_or_else(|| "?".to_string());

    let duration = raw_duration
        .map(|d| format_duration(d.saturating_sub(state.duration_offset)))
        .unwrap_or_else(|| "?".to_string());

    state.previous_used_percentage = current_used;
    save_state(&state_path, &state);

    // Calculate current tokens from current_usage
    let current_tokens = input
        .context_window
        .as_ref()
        .and_then(|c| c.current_usage.as_ref())
        .map(|u| {
            u.input_tokens.unwrap_or(0)
                + u.cache_creation_input_tokens.unwrap_or(0)
                + u.cache_read_input_tokens.unwrap_or(0)
        });

    let current_k = current_tokens
        .map(format_tokens)
        .unwrap_or_else(|| "?".to_string());
    let context_k = context_size
        .map(format_tokens)
        .unwrap_or_else(|| "?".to_string());
    let used_percent_str = used_percent
        .map(|p| format!("{:.0}%", p))
        .unwrap_or_else(|| "?".to_string());
    let ctx_color = context_color(used_percent.unwrap_or(0.0));

    // Git branch (optional segment) - use workspace_dir for detection
    let git_segment = get_git_branch(workspace_dir)
        .map(|branch| format!(" │ {GREEN}🌿 {branch}{RESET}"))
        .unwrap_or_default();

    // Assemble and output the status line
    println!(
        "{CYAN}🤖 {model_name}{RESET} │ \
         {CYAN}⚡ {total_in}⬇· {total_out}⬆·{RESET} │ \
         {ctx_color}📊 {current_k}/{context_k} ({used_percent_str}){RESET} │ \
         {MAGENTA}💰 ${cost}{RESET} │ \
         {BLUE}⏱️ {duration}{RESET} │ \
         {YELLOW}📁 {current_dir}{RESET}{git_segment}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // Formatting tests

    #[test]
    fn test_format_duration_seconds() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(45000), "45s");
    }

    #[test]
    fn test_format_duration_minutes() {
        assert_eq!(format_duration(60000), "1m0s");
        assert_eq!(format_duration(125000), "2m5s");
    }

    #[test]
    fn test_format_duration_hours() {
        assert_eq!(format_duration(3600000), "1h0m");
        assert_eq!(format_duration(3725000), "1h2m");
    }

    #[test]
    fn test_format_tokens() {
        assert_eq!(format_tokens(0), "0k");
        assert_eq!(format_tokens(500), "0k");
        assert_eq!(format_tokens(15234), "15k");
        assert_eq!(format_tokens(200000), "200k");
    }

    #[test]
    fn test_format_cost() {
        assert_eq!(format_cost(0.0), "0.0000");
        assert_eq!(format_cost(1.23456), "1.2346");
    }

    #[test]
    fn test_format_directory_with_home() {
        let home = std::env::var("HOME").unwrap();
        let path = format!("{}/code/project", home);
        assert_eq!(format_directory(&path), "🏠/code/project");
    }

    #[test]
    fn test_format_directory_without_home() {
        assert_eq!(format_directory("/var/log"), "/var/log");
        assert_eq!(format_directory("/tmp/test"), "/tmp/test");
    }

    // Color selection tests

    #[test]
    fn test_context_color_green() {
        assert_eq!(context_color(0.0), GREEN);
        assert_eq!(context_color(49.9), GREEN);
    }

    #[test]
    fn test_context_color_yellow() {
        assert_eq!(context_color(50.0), YELLOW);
        assert_eq!(context_color(79.9), YELLOW);
    }

    #[test]
    fn test_context_color_red() {
        assert_eq!(context_color(80.0), RED);
        assert_eq!(context_color(100.0), RED);
    }

    // JSON parsing tests

    #[test]
    fn test_parse_full_json() {
        let json = r#"{"model":{"display_name":"Opus"}}"#;
        let input: StatusInput = serde_json::from_str(json).unwrap();
        assert_eq!(
            input.model.unwrap().display_name,
            Some("Opus".to_string())
        );
    }

    #[test]
    fn test_parse_missing_fields() {
        let json = r#"{}"#;
        let input: StatusInput = serde_json::from_str(json).unwrap();
        assert!(input.model.is_none());
        assert!(input.cost.is_none());
    }

    #[test]
    fn test_parse_null_current_usage() {
        let json = r#"{"context_window":{"current_usage":null}}"#;
        let input: StatusInput = serde_json::from_str(json).unwrap();
        assert!(input.context_window.unwrap().current_usage.is_none());
    }

    // Context clear detection tests

    #[test]
    fn test_detect_context_clear_large_drop() {
        assert!(detect_context_clear(80.0, 10.0));
        assert!(detect_context_clear(95.0, 5.0));
    }

    #[test]
    fn test_detect_context_clear_small_drop() {
        assert!(!detect_context_clear(80.0, 60.0));
        assert!(!detect_context_clear(50.0, 40.0));
    }

    #[test]
    fn test_detect_context_clear_low_base() {
        // Previous was low — not a context clear, just early in session
        assert!(!detect_context_clear(10.0, 5.0));
        assert!(!detect_context_clear(25.0, 2.0));
    }

    #[test]
    fn test_detect_context_clear_first_run() {
        assert!(!detect_context_clear(0.0, 0.0));
        assert!(!detect_context_clear(0.0, 15.0));
    }

    #[test]
    fn test_detect_context_clear_exact_threshold() {
        // previous > 30 and drop > 30
        assert!(detect_context_clear(31.0, 0.0)); // 31 > 30 and 31-0=31 > 30
        assert!(!detect_context_clear(30.0, 0.0)); // 30 is NOT > 30
        assert!(!detect_context_clear(61.0, 31.0)); // 61 > 30 but 61-31=30 is NOT > 30
        assert!(detect_context_clear(61.0, 30.0)); // 61 > 30 and 61-30=31 > 30
    }

    #[test]
    fn test_detect_context_clear_increasing() {
        assert!(!detect_context_clear(40.0, 60.0));
        assert!(!detect_context_clear(50.0, 80.0));
    }

    // State file path tests

    #[test]
    fn test_state_file_path_with_workspace() {
        let path = state_file_path(Some("/home/user/project"));
        assert!(path.to_str().unwrap().starts_with("/tmp/claude_status_"));
        assert!(path.to_str().unwrap().ends_with(".json"));
    }

    #[test]
    fn test_state_file_path_without_workspace() {
        let path = state_file_path(None);
        assert!(path.to_str().unwrap().starts_with("/tmp/claude_status_"));
        assert!(path.to_str().unwrap().ends_with(".json"));
    }

    #[test]
    fn test_state_file_path_different_workspaces_differ() {
        let path1 = state_file_path(Some("/home/user/project_a"));
        let path2 = state_file_path(Some("/home/user/project_b"));
        assert_ne!(path1, path2);
    }

    #[test]
    fn test_state_file_path_same_workspace_stable() {
        let path1 = state_file_path(Some("/home/user/project"));
        let path2 = state_file_path(Some("/home/user/project"));
        assert_eq!(path1, path2);
    }

    // State persistence tests

    #[test]
    fn test_load_state_missing_file() {
        let path = PathBuf::from("/tmp/claude_status_test_nonexistent_999.json");
        let _ = fs::remove_file(&path); // ensure it doesn't exist
        let state = load_state(&path);
        assert_eq!(state.previous_used_percentage, 0.0);
        assert_eq!(state.cost_offset, 0.0);
        assert_eq!(state.duration_offset, 0);
    }

    #[test]
    fn test_save_and_load_state_roundtrip() {
        let path = PathBuf::from("/tmp/claude_status_test_roundtrip.json");
        let state = State {
            previous_used_percentage: 75.5,
            cost_offset: 1.234,
            duration_offset: 5000,
        };
        save_state(&path, &state);
        let loaded = load_state(&path);
        assert_eq!(loaded.previous_used_percentage, 75.5);
        assert_eq!(loaded.cost_offset, 1.234);
        assert_eq!(loaded.duration_offset, 5000);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_load_state_corrupted_file() {
        let path = PathBuf::from("/tmp/claude_status_test_corrupted.json");
        fs::write(&path, "not valid json {{{").unwrap();
        let state = load_state(&path);
        assert_eq!(state.previous_used_percentage, 0.0);
        assert_eq!(state.cost_offset, 0.0);
        assert_eq!(state.duration_offset, 0);
        let _ = fs::remove_file(&path);
    }
}
