//! Opening a voice model folder without requiring model data.

// Test code: unwrap and expect report a broken fixture.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use engine_host::{EngineError, OnnxSynthesizer};
use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TOKENIZER: &str = r###"{"version":"1.0","truncation":null,"padding":null,"added_tokens":[],"normalizer":null,"pre_tokenizer":{"type":"Whitespace"},"post_processor":null,"decoder":null,"model":{"type":"WordPiece","unk_token":"[UNK]","continuing_subword_prefix":"##","max_input_chars_per_word":100,"vocab":{"[UNK]":0,"word":1}}}"###;
const CONFIG: &str = r#"{"num_codebooks":16,"codebook_size":1024,"d_model":768,"n_heads":12,"n_layers":9,"n_voice_queries":10,"sample_rate":48000}"#;
const MODEL_FILES: [&str; 5] = [
    "text_encoder.onnx",
    "prefix_step.onnx",
    "local_frame_decode.onnx",
    "codec/decode_full.onnx",
    "codec/decode_shared.data",
];

fn temp_dir(name: &str) -> std::io::Result<PathBuf> {
    let path = std::env::temp_dir().join(format!(
        "voice-adapter-fixture-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

fn graph_with_weight_name(name: &[u8]) -> Vec<u8> {
    let mut graph = vec![0x0A, 0x08];
    graph.extend_from_slice(b"location");
    graph.extend_from_slice(&[0x12, name.len() as u8]);
    graph.extend_from_slice(name);
    graph
}

fn complete(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.join("voices"))?;
    std::fs::create_dir_all(dir.join("codec"))?;
    std::fs::write(dir.join("config.json"), CONFIG)?;
    std::fs::write(dir.join("tokenizer.json"), TOKENIZER)?;
    std::fs::write(dir.join("voices/preset.bin"), vec![0_u8; 30_720])?;
    for file in &MODEL_FILES[..3] {
        std::fs::write(dir.join(file), "invented graph bytes")?;
    }
    std::fs::write(
        dir.join(MODEL_FILES[3]),
        graph_with_weight_name(b"decode_shared.data"),
    )?;
    std::fs::write(dir.join(MODEL_FILES[4]), "invented weight bytes")?;
    Ok(())
}

fn backend_text(dir: &Path) -> String {
    match OnnxSynthesizer::open(dir) {
        Err(EngineError::Backend(text)) => text,
        Err(other) => panic!("expected a backend error, got {other}"),
        Ok(_) => panic!("expected open to fail"),
    }
}

fn assert_error_has_no_markers(dir: &Path, content_marker: &str) -> String {
    let text = backend_text(dir);
    assert!(!text.contains(&dir.to_string_lossy().to_string()), "{text}");
    assert!(!text.contains(content_marker), "{text}");
    text
}

#[test]
fn voice_open_of_a_missing_folder_or_file_names_the_file() -> TestResult {
    let parent = temp_dir("missing")?;
    let absent = parent.join("marker-folder");
    assert_eq!(
        backend_text(&absent),
        "cannot read config.json: No such file or directory (os error 2)"
    );

    for missing in ["config.json", "tokenizer.json", "voices/preset.bin"] {
        let dir = parent.join("missing-input");
        complete(&dir)?;
        std::fs::remove_file(dir.join(missing))?;
        let text = backend_text(&dir);
        let expected = match missing {
            "config.json" => "cannot read config.json: No such file or directory (os error 2)",
            "tokenizer.json" => {
                "cannot read tokenizer.json: No such file or directory (os error 2)"
            }
            "voices/preset.bin" => "voice model file is missing: preset.bin",
            _ => unreachable!(),
        };
        assert_eq!(text, expected);
        std::fs::remove_dir_all(&dir)?;
    }

    for missing in MODEL_FILES {
        let dir = parent.join("partial");
        complete(&dir)?;
        std::fs::remove_file(dir.join(missing))?;
        let text = backend_text(&dir);
        let file_name = Path::new(missing)
            .file_name()
            .and_then(|name| name.to_str())
            .expect("model file path has a name");
        let expected = format!("voice model file is missing: {file_name}");
        assert_eq!(text, expected);
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::remove_dir_all(parent)?;
    Ok(())
}

#[test]
fn voice_open_of_a_bad_config_or_tokenizer_names_it() -> TestResult {
    let parent = temp_dir("bad-input")?;
    let config_dir = parent.join("bad-config");
    complete(&config_dir)?;
    std::fs::write(config_dir.join("config.json"), "{")?;
    assert_eq!(
        backend_text(&config_dir),
        "config.json has no key: num_codebooks"
    );

    let tokenizer_dir = parent.join("bad-tokenizer");
    complete(&tokenizer_dir)?;
    std::fs::write(tokenizer_dir.join("tokenizer.json"), "not json")?;
    assert_eq!(
        backend_text(&tokenizer_dir),
        "tokenizer.json is not a valid tokenizer"
    );
    std::fs::remove_dir_all(parent)?;
    Ok(())
}

#[test]
fn voice_file_of_30719_or_30721_bytes_or_not_finite_is_refused() -> TestResult {
    let parent = temp_dir("preset")?;
    for length in [30_719, 30_721] {
        let dir = parent.join(length.to_string());
        complete(&dir)?;
        std::fs::write(dir.join("voices/preset.bin"), vec![0_u8; length])?;
        assert_eq!(backend_text(&dir), "preset.bin has a wrong size");
        std::fs::remove_dir_all(&dir)?;
    }

    let dir = parent.join("non-finite");
    complete(&dir)?;
    let mut bytes = vec![0_u8; 30_720];
    bytes[..4].copy_from_slice(&f32::NAN.to_le_bytes());
    std::fs::write(dir.join("voices/preset.bin"), bytes)?;
    assert_eq!(
        backend_text(&dir),
        "preset.bin holds a value that is not finite"
    );
    std::fs::remove_dir_all(parent)?;
    Ok(())
}

#[test]
fn voice_open_of_a_text_file_as_model_is_a_backend_error() -> TestResult {
    let parent = temp_dir("text-model")?;
    let dir = parent.join("marker-folder");
    complete(&dir)?;
    std::fs::write(
        dir.join("codec/decode_full.onnx"),
        "plain text marker-content",
    )?;
    assert_eq!(
        assert_error_has_no_markers(&dir, "marker-content"),
        "voice model: decode_full.onnx names no plain weight file"
    );

    std::fs::write(
        dir.join("codec/decode_full.onnx"),
        graph_with_weight_name(b"decode_shared.data"),
    )?;
    std::fs::write(dir.join("text_encoder.onnx"), "plain text marker-content")?;
    let text = assert_error_has_no_markers(&dir, "marker-content");
    assert_eq!(text, "voice model: load text_encoder.onnx failed");
    std::fs::remove_dir_all(parent)?;
    Ok(())
}

#[test]
fn another_sample_rate_in_the_config_is_refused_at_open() -> TestResult {
    let parent = temp_dir("rate")?;
    let dir = parent.join("rate");
    complete(&dir)?;
    std::fs::write(dir.join("config.json"), CONFIG.replace("48000", "24000"))?;
    assert_eq!(
        backend_text(&dir),
        "config.json value is not supported: sample_rate"
    );
    std::fs::remove_dir_all(parent)?;
    Ok(())
}

#[test]
fn open_errors_hold_no_folder_and_no_content() -> TestResult {
    let parent = temp_dir("marker-folder-secret")?;
    let dir = parent.join("marker-folder-secret");
    complete(&dir)?;
    let marker = "private-file-content";
    let mut cases: Vec<PathBuf> = Vec::new();

    let missing = parent.join("missing-folder");
    cases.push(missing);

    for name in [
        "config.json",
        "tokenizer.json",
        "voices/preset.bin",
        "text_encoder.onnx",
        "prefix_step.onnx",
        "local_frame_decode.onnx",
        "codec/decode_full.onnx",
        "codec/decode_shared.data",
    ] {
        let missing_file = parent.join(format!("missing-{}", name.replace('/', "-")));
        complete(&missing_file)?;
        std::fs::remove_file(missing_file.join(name))?;
        cases.push(missing_file);
    }

    complete(&dir)?;
    std::fs::write(dir.join("config.json"), marker)?;
    cases.push(dir.clone());

    let tokenizer = parent.join("bad-tokenizer");
    complete(&tokenizer)?;
    std::fs::write(tokenizer.join("tokenizer.json"), marker)?;
    cases.push(tokenizer);

    let graph = parent.join("bad-codec-graph");
    complete(&graph)?;
    std::fs::write(graph.join("codec/decode_full.onnx"), marker)?;
    cases.push(graph);

    let encoder = parent.join("bad-text-graph");
    complete(&encoder)?;
    std::fs::write(encoder.join("text_encoder.onnx"), marker)?;
    cases.push(encoder);

    let wrong_rate = parent.join("wrong-rate");
    complete(&wrong_rate)?;
    std::fs::write(
        wrong_rate.join("config.json"),
        CONFIG.replace("48000", "24000"),
    )?;
    cases.push(wrong_rate);

    for (name, replacement) in [("short", vec![0_u8; 30_719]), ("long", vec![0_u8; 30_721])] {
        let preset = parent.join(format!("bad-preset-{name}"));
        complete(&preset)?;
        std::fs::write(preset.join("voices/preset.bin"), replacement)?;
        cases.push(preset);
    }

    let non_finite = parent.join("non-finite-preset");
    complete(&non_finite)?;
    let mut preset = vec![0_u8; 30_720];
    preset[..4].copy_from_slice(&f32::NAN.to_le_bytes());
    std::fs::write(non_finite.join("voices/preset.bin"), preset)?;
    cases.push(non_finite);

    for failure_dir in cases {
        // No error holds a folder (the case folder or its parent) or file content.
        let text = assert_error_has_no_markers(&failure_dir, marker);
        assert!(
            !text.contains(&parent.to_string_lossy().to_string()),
            "{text}"
        );
        assert!(!text.contains("marker-folder-secret"), "{text}");
    }
    std::fs::remove_dir_all(parent)?;
    Ok(())
}
