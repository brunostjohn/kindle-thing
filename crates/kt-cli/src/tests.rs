//! Unit tests for `kt-cli` parsing, schema introspection, field projection, volume filters,
//! and semantic error mapping.

use crate::{
    args::Cli,
    commands::{online_auth::parse_volume_filter, online_queue::volume_matches_filter},
    convert_ops::parse_message_counts,
    error::{CliError, ErrorCode, exit_code},
    output::project_fields,
    schema::build_schema_json,
};
use clap::CommandFactory as _;
use kt_online::comics_online::ComicVolume;
use serde_json::json;

#[test]
fn clap_command_tree_is_valid() {
    Cli::command().debug_assert();
}

#[test]
fn schema_introspection_covers_all_groups_and_contracts() {
    let root = build_schema_json(None).expect("root schema builds");
    assert_eq!(root["cli"], "kt");
    assert!(root["output_contract"]["stdout"].is_string());
    assert!(root["output_contract"]["stderr"].is_string());
    assert!(root["exit_codes"].is_array());
    assert!(root["progress_events"]["events"].is_array());

    let subs = root["commands"]["subcommands"]
        .as_array()
        .expect("subcommands array");
    let names: Vec<&str> = subs.iter().filter_map(|s| s["name"].as_str()).collect();
    for expected in [
        "book",
        "device",
        "online",
        "calibre",
        "metadata",
        "config",
        "models",
        "schema",
        "guide",
        "completions",
    ] {
        assert!(
            names.contains(&expected),
            "missing top-level command `{expected}` in schema: {names:?}"
        );
    }

    let sub = build_schema_json(Some("book convert")).expect("nested schema builds");
    assert_eq!(sub["commands"]["name"], "convert");
    assert!(
        sub["commands"]["args"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
}

#[test]
fn field_projection_works_on_objects_nested_paths_and_lists() {
    let flat = json!({"a": 1, "b": {"c": 2, "d": 3}, "e": 4});
    let projected = project_fields(flat, &["a".into(), "b.c".into()]);
    assert_eq!(projected, json!({"a": 1, "b.c": 2}));

    let wrapped = json!({
        "count": 2,
        "books": [
            {"title": "Dune", "author": "Frank Herbert", "size": 100},
            {"title": "Foundation", "author": "Isaac Asimov", "size": 200}
        ]
    });
    let projected_list = project_fields(wrapped, &["title".into(), "author".into()]);
    assert_eq!(
        projected_list,
        json!({
            "count": 2,
            "books": [
                {"title": "Dune", "author": "Frank Herbert"},
                {"title": "Foundation", "author": "Isaac Asimov"}
            ]
        })
    );
}

#[test]
fn parse_message_counts_handles_common_progress_strings() {
    assert_eq!(
        parse_message_counts("Processing page 42 of 227"),
        Some((42, 227))
    );
    assert_eq!(parse_message_counts("Encoding 10/50"), Some((10, 50)));
    assert_eq!(parse_message_counts("Splitting page 5 of 0"), None);
    assert_eq!(parse_message_counts("Building KFX container"), None);
}

#[test]
fn volume_filter_parses_ranges_and_matches_comic_volume_strings() {
    assert_eq!(parse_volume_filter("all").unwrap(), None);
    assert_eq!(
        parse_volume_filter("1-3,5").unwrap(),
        Some(vec![1, 2, 3, 5])
    );
    assert!(parse_volume_filter("5-2").is_err());
    assert!(parse_volume_filter("abc").is_err());

    let mk = |num: &str| ComicVolume {
        volume_number: num.to_owned(),
        title: format!("Vol {num}"),
        chapter_range_label: "Ch. 1-10".to_owned(),
        is_estimated: false,
        cover_url: None,
        chapters: Vec::new(),
    };
    let wanted = vec![1, 3, 12];
    assert!(volume_matches_filter(&mk("1"), 1, &wanted));
    assert!(volume_matches_filter(&mk("03"), 2, &wanted));
    assert!(volume_matches_filter(&mk("12.5"), 5, &wanted));
    assert!(!volume_matches_filter(&mk("2"), 1, &wanted));
    assert!(volume_matches_filter(&mk("Extras"), 3, &wanted));
}

#[test]
fn error_taxonomy_maps_semantic_exit_codes() {
    assert_eq!(ErrorCode::UsageError.exit_code(), exit_code::USAGE);
    assert_eq!(
        ErrorCode::ConfirmationRequired.exit_code(),
        exit_code::USAGE
    );
    assert_eq!(ErrorCode::NotFound.exit_code(), exit_code::NOT_FOUND);
    assert_eq!(
        ErrorCode::DeviceNotConnected.exit_code(),
        exit_code::NOT_FOUND
    );
    assert_eq!(
        ErrorCode::AuthRequired.exit_code(),
        exit_code::AUTH_OR_LIMIT
    );
    assert_eq!(ErrorCode::RateLimited.exit_code(), exit_code::AUTH_OR_LIMIT);
    assert_eq!(ErrorCode::Conflict.exit_code(), exit_code::CONFLICT);
    assert_eq!(ErrorCode::DrmProtected.exit_code(), exit_code::CONFLICT);
    assert_eq!(
        ErrorCode::TransientNetwork.exit_code(),
        exit_code::TRANSIENT
    );
    assert_eq!(ErrorCode::DeviceBusy.exit_code(), exit_code::TRANSIENT);
    assert_eq!(ErrorCode::ConfigError.exit_code(), exit_code::CONFIG);

    let limit = CliError::from_anyhow(
        anyhow::anyhow!("Daily download limit reached for guest IP"),
        "download",
    );
    assert_eq!(limit.inner.code, ErrorCode::RateLimited);
    assert_eq!(limit.exit_code(), exit_code::AUTH_OR_LIMIT);
    assert!(limit.inner.fix.is_some());

    let busy = CliError::from_anyhow(anyhow::anyhow!("USB device is resource busy"), "device");
    assert_eq!(busy.inner.code, ErrorCode::DeviceBusy);
    assert!(busy.inner.transient);
    assert_eq!(busy.exit_code(), exit_code::TRANSIENT);
}
