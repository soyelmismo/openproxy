//! Shared `build.rs` guards enforcing that production `src/` directories never
//! contain inline tests, test files, or `tests/` subdirectories (all tests must
//! live under the crate's dedicated `tests/` directory, linked via
//! `#[cfg(test)] #[path = "../tests/..."] mod ...;` when unit-level access is
//! needed).

use std::fs;
use std::path::Path;

/// Scan `$CARGO_MANIFEST_DIR/src` and panic if any test file, `tests/`
/// directory, `#![cfg(test)]`, inline test attribute, inline test module, or
/// `#[cfg(test)] mod <name>;` without an external `#[path = "../..."]` exists
/// inside `src/`.
pub fn verify_src_guards() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|e| panic!("CARGO_MANIFEST_DIR not set: {e}"));
    verify_src_dir(&Path::new(&manifest_dir).join("src"));
}

#[derive(Debug)]
enum Token {
    Attr {
        is_inner: bool,
        body: String,
        line: usize,
    },
    Ident {
        text: String,
        line: usize,
    },
    Punct(char),
}

fn raw_string_prefix_len(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        return None;
    }
    if bytes[i] == b'r' {
        Some(1)
    } else if (bytes[i] == b'b' || bytes[i] == b'c') && i + 1 < bytes.len() && bytes[i + 1] == b'r'
    {
        Some(2)
    } else {
        None
    }
}

fn skip_raw_string(bytes: &[u8], start: usize, hashes: usize, line: &mut usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            *line += 1;
        }
        if bytes[i] == b'"'
            && i + 1 + hashes <= bytes.len()
            && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
        {
            return i + 1 + hashes;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_quoted_string(bytes: &[u8], start: usize, line: &mut usize) -> usize {
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                *line += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'\n' {
            *line += 1;
        }
        if bytes[i] == b'"' {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_block_comment(bytes: &[u8], start: usize, line: &mut usize) -> usize {
    let mut i = start;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'\n' {
            *line += 1;
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn read_attribute(
    content: &str,
    bytes: &[u8],
    open_bracket: usize,
    line: &mut usize,
) -> (String, usize) {
    let mut i = open_bracket + 1;
    let mut depth = 1usize;
    let mut body = String::new();

    while i < bytes.len() && depth > 0 {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i + 2, line);
            continue;
        }
        if let Some(pfx) = raw_string_prefix_len(bytes, i) {
            let mut j = i + pfx;
            while j < bytes.len() && bytes[j] == b'#' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let hashes = j - (i + pfx);
                let end = skip_raw_string(bytes, j + 1, hashes, line);
                body.push_str(&content[i..end]);
                i = end;
                continue;
            }
        }
        if bytes[i] == b'"' {
            let end = skip_quoted_string(bytes, i + 1, line);
            body.push_str(&content[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'[' {
            depth += 1;
            body.push('[');
            i += 1;
            continue;
        }
        if bytes[i] == b']' {
            depth -= 1;
            if depth > 0 {
                body.push(']');
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'\n' {
            *line += 1;
        }
        if let Some(ch) = content[i..].chars().next() {
            body.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    (body, i)
}

fn tokenize_rust(content: &str) -> Vec<Token> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if i + 1 < len && b == b'/' && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < len && b == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i + 2, &mut line);
            continue;
        }
        if let Some(pfx) = raw_string_prefix_len(bytes, i) {
            let mut j = i + pfx;
            while j < len && bytes[j] == b'#' {
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                let hashes = j - (i + pfx);
                i = skip_raw_string(bytes, j + 1, hashes, &mut line);
                continue;
            }
        }
        if b == b'"' {
            i = skip_quoted_string(bytes, i + 1, &mut line);
            continue;
        }
        if b == b'\'' {
            if i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                i += 4;
                continue;
            }
            if i + 2 < len && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                i += 3;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'#' {
            let attr_line = line;
            let mut j = i + 1;
            let mut is_inner = false;
            while j < len && bytes[j].is_ascii_whitespace() {
                if bytes[j] == b'\n' {
                    line += 1;
                }
                j += 1;
            }
            if j < len && bytes[j] == b'!' {
                is_inner = true;
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    if bytes[j] == b'\n' {
                        line += 1;
                    }
                    j += 1;
                }
            }
            if j < len && bytes[j] == b'[' {
                let (body, next_i) = read_attribute(content, bytes, j, &mut line);
                tokens.push(Token::Attr {
                    is_inner,
                    body,
                    line: attr_line,
                });
                i = next_i;
                continue;
            }
            tokens.push(Token::Punct('#'));
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Token::Ident {
                text: content[start..i].to_string(),
                line,
            });
            continue;
        }
        if let Some(ch) = content[i..].chars().next() {
            tokens.push(Token::Punct(ch));
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    tokens
}

fn is_forbidden_test_attr(norm: &str) -> bool {
    norm == "test"
        || norm.ends_with("::test")
        || norm.contains("::test(")
        || (norm.starts_with("cfg_attr(")
            && (norm.contains(",test)")
                || norm.contains(",test,")
                || norm.contains("::test)")
                || norm.contains("::test,")
                || norm.contains("::test(")))
}

fn extract_external_test_path(body: &str) -> bool {
    let Some((lhs, rhs)) = body.split_once('=') else {
        return false;
    };
    if lhs.trim() != "path" {
        return false;
    }
    let rhs = rhs.trim();
    let Some(rest) = rhs.strip_prefix('"') else {
        return false;
    };
    let Some(end) = rest.find('"') else {
        return false;
    };
    let path_val = &rest[..end];
    path_val.starts_with("../")
}

fn skip_visibility(tokens: &[Token], start: usize) -> usize {
    let mut i = start;
    if matches!(tokens.get(i), Some(Token::Ident { text, .. }) if text == "pub") {
        i += 1;
        if matches!(tokens.get(i), Some(Token::Punct('('))) {
            let mut depth = 1usize;
            i += 1;
            while i < tokens.len() && depth > 0 {
                match &tokens[i] {
                    Token::Punct('(') => depth += 1,
                    Token::Punct(')') => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
        }
    }
    i
}

fn check_file_guards(path: &Path, content: &str) {
    let tokens = tokenize_rust(content);
    let mut i = 0usize;
    let mut pending_cfg_test_line: Option<usize> = None;
    let mut pending_external_test_path = false;

    while i < tokens.len() {
        match &tokens[i] {
            Token::Attr {
                is_inner,
                body,
                line,
            } => {
                let norm: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                if *is_inner {
                    assert!(
                        norm != "cfg(test)",
                        "INNER CFG(TEST) FORBIDDEN IN SRC: `{}:{line}` contains `#![{body}]`. Move test-only modules into `tests/`.",
                        path.display(),
                    );
                } else {
                    assert!(
                        !is_forbidden_test_attr(&norm),
                        "INLINE TEST FORBIDDEN IN SRC: `{}:{line}` contains `#[{body}]`. Move all tests into `tests/`.",
                        path.display(),
                    );
                    if norm == "cfg(test)" {
                        pending_cfg_test_line = Some(*line);
                    } else if extract_external_test_path(body) {
                        pending_external_test_path = true;
                    }
                }
                i += 1;
            }
            _ => {
                let after_vis = skip_visibility(&tokens, i);
                if matches!(tokens.get(after_vis), Some(Token::Ident { text, .. }) if text == "mod")
                    && let Some(Token::Ident {
                        text: mod_name,
                        line: mod_line,
                    }) = tokens.get(after_vis + 1)
                {
                    match tokens.get(after_vis + 2) {
                        Some(Token::Punct('{')) => {
                            if mod_name == "tests"
                                || mod_name.ends_with("_tests")
                                || mod_name.ends_with("_test")
                            {
                                panic!(
                                    "INLINE TEST MODULE FORBIDDEN IN SRC: `{}:{mod_line}` defines `mod {mod_name} {{ ... }}`. Move it into `tests/` and link via `#[path = \"../tests/...\"]`.",
                                    path.display(),
                                );
                            }
                        }
                        Some(Token::Punct(';')) => {
                            if let Some(cfg_line) = pending_cfg_test_line
                                && !pending_external_test_path
                            {
                                panic!(
                                    "CFG(TEST) MODULE IN SRC FORBIDDEN: `{}:{mod_line}` declares `#[cfg(test)] mod {mod_name};` (cfg at line {cfg_line}) without an external `#[path = \"../tests/...\"]`. Move the module into `tests/`.",
                                    path.display(),
                                );
                            }
                        }
                        _ => {}
                    }
                    pending_cfg_test_line = None;
                    pending_external_test_path = false;
                    i = after_vis + 2;
                    continue;
                }
                pending_cfg_test_line = None;
                pending_external_test_path = false;
                i += 1;
            }
        }
    }
}

fn is_forbidden_test_file(file_name: &str) -> bool {
    file_name == "tests.rs"
        || file_name.ends_with("_tests.rs")
        || file_name.ends_with("_test.rs")
        || file_name == "test_helpers.rs"
        || file_name == "test_support.rs"
        || file_name == "test_utils.rs"
        || file_name == "test_util.rs"
        || file_name == "testutil.rs"
}

/// Scan `src_dir` recursively and panic on any forbidden test file, `tests/`
/// directory, `#![cfg(test)]`, inline test attribute, inline test module, or
/// un-relocated `#[cfg(test)] mod <name>;`.
pub fn verify_src_dir(src_dir: &Path) {
    fn walk(dir: &Path) {
        println!("cargo:rerun-if-changed={}", dir.display());
        let entries =
            fs::read_dir(dir).unwrap_or_else(|e| panic!("Failed to read {}: {e}", dir.display()));
        for entry in entries {
            let entry = entry.unwrap_or_else(|e| panic!("Failed to read dir entry: {e}"));
            let path = entry.path();
            if path.is_dir() {
                let dir_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                assert!(
                    dir_name != "tests",
                    "TEST DIR IN SRC FORBIDDEN: `{}` must live under `tests/` instead of `src/`.",
                    path.display()
                );
                walk(&path);
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("rs") {
                continue;
            }
            println!("cargo:rerun-if-changed={}", path.display());
            let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            assert!(
                !is_forbidden_test_file(file_name),
                "TEST FILE IN SRC FORBIDDEN: `{}` must live under `tests/` instead of `src/`.",
                path.display()
            );

            let content = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("Failed to read {}: {e}", path.display()));
            check_file_guards(&path, &content);
        }
    }

    if src_dir.exists() {
        walk(src_dir);
    }
}
