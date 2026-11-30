use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempSrcDir(PathBuf);

impl TempSrcDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("op-build-guards-{label}-{pid}-{n}"));
        if let Err(e) = fs::create_dir_all(&dir) {
            panic!("create temp src dir: {e}");
        }
        Self(dir)
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            panic!("create parent dir: {e}");
        }
        if let Err(e) = fs::write(&path, content) {
            panic!("write temp file: {e}");
        }
    }
}

impl Drop for TempSrcDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_guard_panics(label: &str, rel: &str, content: &str, expected_substr: &str) {
    let dir = TempSrcDir::new(label);
    dir.write(rel, content);
    let res = std::panic::catch_unwind(|| {
        openproxy_build_guards::verify_src_dir(&dir.0);
    });
    let Err(err) = res else {
        panic!("expected panic for {label}");
    };
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains(expected_substr),
        "{label}: expected panic containing {expected_substr:?}, got: {msg:?}"
    );
}

#[test]
fn allows_legitimate_external_test_module_and_cfg_test_helpers() {
    let dir = TempSrcDir::new("legit");
    dir.write(
        "lib.rs",
        r##"
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub fn add(a: i32, b: i32) -> i32 {
    let _comment_like = "#[test] mod tests { fn x() {} }";
    // #[tokio::test]
    /* #[cfg(test)] mod helper; */
    a + b
}

#[cfg(test)]
pub(crate) fn test_only_hook() -> i32 {
    42
}

#[cfg(test)]
#[path = "../tests/unit/lib_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/oauth__antigravity__test_util.rs"]
pub(crate) mod test_util;
"##,
    );
    openproxy_build_guards::verify_src_dir(&dir.0);
}

#[test]
fn blocks_forbidden_test_filenames_including_test_util_and_testutil() {
    for file in ["test_util.rs", "testutil.rs", "foo_tests.rs", "tests.rs"] {
        assert_guard_panics(
            file,
            file,
            "pub fn helper() {}\n",
            "TEST FILE IN SRC FORBIDDEN",
        );
    }
}

#[test]
fn blocks_inner_cfg_test_attribute() {
    assert_guard_panics(
        "inner_cfg_test",
        "helper.rs",
        "#![cfg(test)]\npub fn f() {}\n",
        "INNER CFG(TEST) FORBIDDEN IN SRC",
    );
    assert_guard_panics(
        "inner_cfg_test_spaces",
        "helper.rs",
        "#![ cfg ( test ) ]\npub fn f() {}\n",
        "INNER CFG(TEST) FORBIDDEN IN SRC",
    );
}

#[test]
fn blocks_cfg_test_mod_without_external_path() {
    assert_guard_panics(
        "cfg_test_mod_no_path",
        "lib.rs",
        "#[cfg(test)]\nmod mock_repo;\n",
        "CFG(TEST) MODULE IN SRC FORBIDDEN",
    );
    assert_guard_panics(
        "cfg_test_mod_in_src_path",
        "lib.rs",
        "#[cfg(test)]\n#[path = \"latency_budget/testutil.rs\"]\nmod testutil;\n",
        "CFG(TEST) MODULE IN SRC FORBIDDEN",
    );
}

#[test]
fn blocks_inline_test_attributes_multiline_shared_line_and_cfg_attr() {
    let cases = [
        ("same_line_ignore", "#[ignore] #[test]\nfn f() {}\n"),
        (
            "multiline_tokio_test",
            "#[tokio::test(\n    flavor = \"multi_thread\"\n)]\nasync fn f() {}\n",
        ),
        ("spaced_test_attr", "#[ test ]\nfn f() {}\n"),
        ("custom_macro_test", "#[rstest::test]\nfn f() {}\n"),
        (
            "cfg_attr_test",
            "#[cfg_attr(feature = \"extra\", test)]\nfn f() {}\n",
        ),
    ];
    for (name, src) in cases {
        assert_guard_panics(name, "lib.rs", src, "INLINE TEST FORBIDDEN IN SRC");
    }
}

#[test]
fn blocks_inline_test_modules_with_attrs_visibility_or_newline_brace() {
    let cases = [
        ("same_line_cfg", "#[cfg(test)] mod tests { fn x() {} }\n"),
        ("pub_super", "pub(super) mod foo_tests { fn x() {} }\n"),
        ("pub_in", "pub(in crate::bar) mod bar_test { fn x() {} }\n"),
        (
            "newline_brace",
            "pub(crate) mod tests\n{\n    fn x() {}\n}\n",
        ),
    ];
    for (name, src) in cases {
        assert_guard_panics(name, "lib.rs", src, "INLINE TEST MODULE FORBIDDEN IN SRC");
    }
}
