//! End-to-end subprocess contract tests for the `kt` binary:
//! - Dual-mode output (`stdout` = pure JSON envelope, `stderr` = structured NDJSON progress)
//! - Zero ANSI escapes in piped output
//! - Semantic exit codes (`0`, `2`, `78`, etc.)
//! - `--fields` projection, `--dry-run`, non-interactive `--yes` guard
//! - Real `book inspect`, `book convert` (EPUB + comic), `book merge`, `book split`, and offline `clippings` export.

use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use uuid::Uuid;

fn kt_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kt")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-cli-test-{label}-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_kt(args: &[&str]) -> Output {
    Command::new(kt_bin())
        .args(args)
        .env_remove("KT_FORMAT")
        .env_remove("NO_COLOR")
        .output()
        .expect("spawn kt binary")
}

fn parse_stdout_json(out: &Output) -> Value {
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        !s.contains("\x1b["),
        "stdout must never contain ANSI escapes in JSON mode: {s}"
    );
    serde_json::from_str(&s).unwrap_or_else(|e| {
        panic!(
            "stdout was not valid JSON ({e}):\nSTDOUT:\n{s}\nSTDERR:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn parse_stderr_ndjson(out: &Output) -> Vec<Value> {
    let s = String::from_utf8_lossy(&out.stderr);
    assert!(
        !s.contains("\x1b["),
        "stderr must never contain ANSI escapes in NDJSON progress mode: {s}"
    );
    s.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap_or_else(|e| {
                panic!("non-JSON line on stderr in NDJSON progress mode ({e}): {line}")
            })
        })
        .collect()
}

#[test]
fn schema_and_guide_emit_valid_envelopes() {
    let out = run_kt(&["schema", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let v = parse_stdout_json(&out);
    assert_eq!(v["status"], "ok");
    assert_eq!(v["command"], "schema");
    assert_eq!(v["data"]["cli"], "kt");

    let sub = run_kt(&["schema", "book convert", "--json"]);
    assert_eq!(sub.status.code(), Some(0));
    let sv = parse_stdout_json(&sub);
    assert_eq!(sv["data"]["commands"]["name"], "convert");

    let guide = run_kt(&["guide", "--json"]);
    assert_eq!(guide.status.code(), Some(0));
    let gv = parse_stdout_json(&guide);
    assert_eq!(gv["status"], "ok");
    assert!(
        gv["data"]["guide"]
            .as_str()
            .is_some_and(|t| t.contains("kt book convert"))
    );
}

#[test]
fn usage_errors_return_exit_2_and_json_envelope_when_piped() {
    let out = run_kt(&["--not-a-real-flag", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let v = parse_stdout_json(&out);
    assert_eq!(v["status"], "error");
    assert_eq!(v["error"]["code"], "USAGE_ERROR");
    assert_eq!(v["error"]["exit_code"], 2);
    assert!(v["error"]["fix"].is_string());
}

#[test]
fn config_set_show_fields_and_invalid_key_exit_78() {
    let data = temp_dir("config");
    let data_s = data.to_str().unwrap();

    let set = run_kt(&[
        "--data-dir",
        data_s,
        "config",
        "set",
        "kindle_model=colorsoft",
        "smart_compression_profile=crisp",
        "device_folder_layout=by_author_series",
        "--json",
    ]);
    assert_eq!(set.status.code(), Some(0));
    let sv = parse_stdout_json(&set);
    assert_eq!(sv["status"], "ok");
    assert_eq!(sv["data"]["updated"].as_array().map(Vec::len), Some(3));

    let show = run_kt(&[
        "--data-dir",
        data_s,
        "config",
        "show",
        "--fields",
        "kindle_model,smart_compression_profile",
        "--json",
    ]);
    assert_eq!(show.status.code(), Some(0));
    let proj = parse_stdout_json(&show);
    let obj = proj["data"].as_object().expect("projected object");
    assert_eq!(obj.len(), 2);
    assert_eq!(obj["kindle_model"], "colorsoft");
    assert_eq!(obj["smart_compression_profile"], "crisp");

    let scribe = run_kt(&[
        "--data-dir",
        data_s,
        "config",
        "set",
        "kindle_model=scribe_11",
        "--json",
    ]);
    assert_eq!(scribe.status.code(), Some(0));
    let scribe_show = run_kt(&[
        "--data-dir",
        data_s,
        "config",
        "show",
        "--fields",
        "kindle_model",
        "--json",
    ]);
    assert_eq!(
        parse_stdout_json(&scribe_show)["data"]["kindle_model"],
        "scribe_11"
    );

    let bad = run_kt(&[
        "--data-dir",
        data_s,
        "config",
        "set",
        "totally_bogus_setting=42",
        "--json",
    ]);
    assert_eq!(bad.status.code(), Some(78));
    let bv = parse_stdout_json(&bad);
    assert_eq!(bv["status"], "error");
    assert_eq!(bv["error"]["code"], "CONFIG_ERROR");
    assert_eq!(bv["error"]["exit_code"], 78);

    let _ = fs::remove_dir_all(&data);
}

#[test]
fn destructive_commands_enforce_yes_and_support_dry_run() {
    let blocked = run_kt(&["device", "delete", "Kindle Thing/Fake.kfx", "--json"]);
    assert_eq!(blocked.status.code(), Some(2));
    let bv = parse_stdout_json(&blocked);
    assert_eq!(bv["status"], "error");
    assert_eq!(bv["error"]["code"], "CONFIRMATION_REQUIRED");
    assert!(
        bv["error"]["fix"]
            .as_str()
            .is_some_and(|s| s.contains("--yes"))
    );

    let dry = run_kt(&[
        "device",
        "delete",
        "Kindle Thing/Fake.kfx",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry.status.code(), Some(0));
    let dv = parse_stdout_json(&dry);
    assert_eq!(dv["status"], "ok");
    assert_eq!(dv["data"]["dry_run"], true);
}

#[test]
fn offline_clippings_parse_and_markdown_export() {
    let dir = temp_dir("clippings");
    let clip_path = dir.join("My Clippings.txt");
    let md_path = dir.join("highlights.md");
    fs::write(
        &clip_path,
        concat!(
            "Dune (Frank Herbert)\r\n",
            "- Your Highlight on page 12 | Location 180-185 | Added on Monday, January 1, 2024 10:00:00 AM\r\n",
            "\r\n",
            "Fear is the mind-killer.\r\n",
            "==========\r\n"
        ),
    )
    .expect("write clippings");

    let out = run_kt(&[
        "device",
        "clippings",
        "--file",
        clip_path.to_str().unwrap(),
        "--export",
        "markdown",
        "--output",
        md_path.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let v = parse_stdout_json(&out);
    assert_eq!(v["status"], "ok");
    assert_eq!(v["data"]["total_books"], 1);
    assert_eq!(v["data"]["total_entries"], 1);
    let md = fs::read_to_string(&md_path).expect("exported markdown");
    assert!(md.contains("Dune"));
    assert!(md.contains("Fear is the mind-killer."));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn book_inspect_and_convert_epub_and_comic_stream_ndjson_progress() {
    let data = temp_dir("convert");
    let export_dir = data.join("exported");
    let epub = repo_root().join("fixtures/ordinary-book.epub");
    let comic_dir = repo_root().join("fixtures/comic-pages");

    // 1. Inspect EPUB
    let insp = run_kt(&[
        "--data-dir",
        data.to_str().unwrap(),
        "book",
        "inspect",
        epub.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(insp.status.code(), Some(0));
    let iv = parse_stdout_json(&insp);
    assert_eq!(iv["status"], "ok");
    assert_eq!(iv["data"]["count"], 1);
    assert_eq!(iv["data"]["items"][0]["kind"], "book");

    // 2. Convert EPUB with explicit NDJSON progress on stderr + bundle export
    let conv_epub = run_kt(&[
        "--data-dir",
        data.to_str().unwrap(),
        "book",
        "convert",
        epub.to_str().unwrap(),
        "--export-to",
        export_dir.to_str().unwrap(),
        "--json",
        "--progress",
        "ndjson",
    ]);
    assert_eq!(conv_epub.status.code(), Some(0));
    let cv = parse_stdout_json(&conv_epub);
    assert_eq!(cv["status"], "ok");
    let kfx_path = PathBuf::from(cv["data"]["items"][0]["output"].as_str().unwrap());
    assert!(kfx_path.is_file(), "KFX output should exist: {kfx_path:?}");
    let head = fs::read(&kfx_path).expect("read kfx");
    assert_eq!(&head[..4], b"CONT", "output must be valid KFX container");
    assert!(cv["data"]["items"][0]["exported_path"].is_string());

    let events = parse_stderr_ndjson(&conv_epub);
    let types: Vec<&str> = events.iter().filter_map(|e| e["event"].as_str()).collect();
    assert!(types.contains(&"start"), "missing start event: {types:?}");
    assert!(
        types.contains(&"item_start"),
        "missing item_start: {types:?}"
    );
    assert!(
        types.contains(&"progress"),
        "missing progress event: {types:?}"
    );
    assert!(types.contains(&"item_done"), "missing item_done: {types:?}");
    assert!(types.contains(&"done"), "missing done event: {types:?}");

    // 3. Convert comic folder with --model colorsoft --profile compact + NDJSON progress
    let conv_comic = run_kt(&[
        "--data-dir",
        data.to_str().unwrap(),
        "book",
        "convert",
        comic_dir.to_str().unwrap(),
        "--model",
        "colorsoft",
        "--profile",
        "compact",
        "--json",
        "--progress",
        "ndjson",
    ]);
    assert_eq!(conv_comic.status.code(), Some(0));
    let cmv = parse_stdout_json(&conv_comic);
    assert_eq!(cmv["status"], "ok");
    assert_eq!(cmv["data"]["items"][0]["kind"], "comic");
    assert_eq!(cmv["data"]["items"][0]["pages"], 3);
    let comic_events = parse_stderr_ndjson(&conv_comic);
    assert!(
        comic_events
            .iter()
            .any(|e| e["event"] == "done" && e["ok"] == true),
        "comic stderr must end with ok=true done event"
    );

    // 4. Merge comic folder -> CBZ, then split CBZ -> 2 parts
    let merged_cbz = data.join("merged.cbz");
    let split_dir = data.join("split");
    let merge = run_kt(&[
        "--data-dir",
        data.to_str().unwrap(),
        "book",
        "merge",
        comic_dir.to_str().unwrap(),
        "--mode",
        "comic",
        "--output",
        merged_cbz.to_str().unwrap(),
        "--title",
        "CLI Merged Vol 1",
        "--json",
        "--progress",
        "ndjson",
    ]);
    assert_eq!(merge.status.code(), Some(0));
    let mv = parse_stdout_json(&merge);
    assert_eq!(mv["data"]["count"], 3);
    assert!(merged_cbz.is_file());

    let split = run_kt(&[
        "--data-dir",
        data.to_str().unwrap(),
        "book",
        "split",
        merged_cbz.to_str().unwrap(),
        "--parts",
        "2",
        "--output-dir",
        split_dir.to_str().unwrap(),
        "--json",
        "--progress",
        "ndjson",
    ]);
    assert_eq!(split.status.code(), Some(0));
    let spv = parse_stdout_json(&split);
    assert_eq!(spv["data"]["count"], 2);

    let _ = fs::remove_dir_all(&data);
}

#[test]
fn config_install_skill_installs_and_uninstalls_both_global_folders() {
    let home = temp_dir("skill-home");
    let home_s = home.to_str().unwrap();

    let dry = run_kt(&[
        "config",
        "install-skill",
        "--home",
        home_s,
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry.status.code(), Some(0));
    let dv = parse_stdout_json(&dry);
    assert_eq!(dv["data"]["dry_run"], true);
    assert!(!home.join(".agents").exists());
    assert!(!home.join(".claude").exists());

    let inst = run_kt(&["config", "install-skill", "--home", home_s, "--json"]);
    assert_eq!(inst.status.code(), Some(0));
    let iv = parse_stdout_json(&inst);
    assert_eq!(iv["status"], "ok");
    assert_eq!(iv["data"]["installed"], true);
    assert_eq!(iv["data"]["paths"].as_array().map(Vec::len), Some(2));
    assert!(
        home.join(".agents/skills/kindle-thing-cli/SKILL.md")
            .is_file()
    );
    assert!(
        home.join(".claude/skills/kindle-thing-cli/SKILL.md")
            .is_file()
    );

    let rem = run_kt(&[
        "config",
        "install-skill",
        "--home",
        home_s,
        "--uninstall",
        "--json",
    ]);
    assert_eq!(rem.status.code(), Some(0));
    let rv = parse_stdout_json(&rem);
    assert_eq!(rv["data"]["uninstalled"], true);
    assert!(
        !home
            .join(".agents/skills/kindle-thing-cli/SKILL.md")
            .exists()
    );
    assert!(
        !home
            .join(".claude/skills/kindle-thing-cli/SKILL.md")
            .exists()
    );

    let _ = fs::remove_dir_all(&home);
}
