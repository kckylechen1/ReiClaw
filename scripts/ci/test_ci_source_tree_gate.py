import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

import source_tree_gate as gate

PACKAGE = '[package]\nname = "{name}"\n\n[lints]\nworkspace = true\n'


def workspace(files):
    root = Path(tempfile.mkdtemp())
    for rel, text in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(text))
    return root


def paths(violations, check):
    return sorted(v.path for v in violations if v.check == check)


class OrphanTests(unittest.TestCase):
    def test_follows_rustc_module_resolution(self):
        root = workspace({
            "Cargo.toml": '[workspace]\nmembers = ["crates/a", "crates/b", "crates/c"]\n\n'
            + PACKAGE.format(name="root"),
            # A crate root resolves children beside itself whatever its name.
            # Literals and comments never count as code, and a comment still
            # separates tokens.
            "src/main.rs": """
                mod cli;
                #[cfg(feature = "extra")]
                mod gated;
                mod outer {
                    const OPEN: char = '{';
                    const TEXT: &str = "}; mod ghost;";
                    const SNIPPET: &str = r##"include!("ghost.rs")"##;
                    mod inner;
                }
                #[path = r"raw_impl.rs"]
                mod raw;
                #[path = "impls"]
                mod api {
                    mod child;
                }
                mod/* note */spliced;
                // mod commented;
                fn label() -> u8 {
                    let ghost = 7;
                    'r#mod: loop {
                        break 'r#mod ghost;
                    }
                }
            """,
            "src/raw_impl.rs": "",
            "src/impls/child.rs": "",
            "src/spliced.rs": "",
            # A non-mod-rs file's children live in a directory named after it;
            # a top-level #[path] is relative to the file's own directory.
            "src/cli.rs": '#[path = "shared_impl.rs"]\nmod shared;\nmod nested;\n',
            "src/cli/nested.rs": "",
            # rustc treats a #[path] file as mod-rs for its own children.
            "src/shared_impl.rs": "mod sibling;\n",
            "src/sibling.rs": "",
            "src/gated/mod.rs": "",
            "src/outer/inner.rs": "",
            "src/ghost.rs": "",
            "src/commented.rs": "",
            "tests/suite.rs": "mod helpers;\n",
            "tests/helpers/mod.rs": 'include!(r"cases.rs");\n',
            "tests/helpers/cases.rs": "",
            "crates/a/Cargo.toml": PACKAGE.format(name="a"),
            # An inline module shadows the file of the same name.
            "crates/a/src/lib.rs": "mod b;\nmod shadowed {}\n",
            # Inside an inline module of a non-mod-rs file, #[path] starts in
            # the file's module directory.
            "crates/a/src/b.rs": 'mod inl {\n    #[path = "x.rs"]\n    mod y;\n}\n',
            "crates/a/src/b/inl/x.rs": "",
            "crates/a/src/shadowed.rs": "",
            # Cargo's target settings decide the roots: an overridden lib path
            # retires src/lib.rs, and autotests = false retires tests/*.rs.
            "crates/b/Cargo.toml": '[package]\nname = "b"\nautotests = false\n\n'
            '[lib]\npath = "src/actual.rs"\n',
            "crates/b/src/actual.rs": "",
            "crates/b/src/lib.rs": "",
            "crates/b/tests/stale.rs": "",
            # An explicit [lib] keeps its default path when discovery is off.
            "crates/c/Cargo.toml": '[package]\nname = "c"\nautolib = false\n\n[lib]\nname = "renamed"\n',
            "crates/c/src/lib.rs": "",
        })
        self.assertEqual(
            paths(gate.Workspace(root).orphans(), "orphans"),
            [
                "crates/a/src/shadowed.rs",
                "crates/b/src/lib.rs",
                "crates/b/tests/stale.rs",
                "src/commented.rs",
                "src/ghost.rs",
            ],
        )


class SilencingTests(unittest.TestCase):
    def test_rejects_module_wide_silencing_and_stale_exceptions(self):
        root = workspace({
            "Cargo.toml": "[workspace]\nmembers = []\n\n" + PACKAGE.format(name="root"),
            "src/lib.rs": """
                #![allow(clippy::too_many_lines, reason = "dead_code is only text here")]
                mod inner;
                #[allow(unused_imports)]
                mod legacy;
                mod item;
                mod nested;
                mod tests;
                mod unicode;
                mod combining;
                mod clean;
            """,
            "src/inner.rs": "#![cfg_attr(test, allow(non_snake_case), allow(unused))]\n",
            "src/legacy.rs": "",
            "src/nested.rs": "#![cfg_attr(test, cfg_attr(unix, expect(dead_code)))]\n",
            "src/tests.rs": "mod cases {\n    #![allow(unused_variables)]\n}\n",
            "src/unicode.rs": "mod 模块 {\n    #![allow(dead_code)]\n}\n"
            "mod \u2118 {\n    #![allow(dead_code)]\n}\n",
            "src/combining.rs": "mod a\u0301 {\n    #![allow(dead_code)]\n}\n",
            # Item-level allows, function-scoped inner attributes and text in
            # literals are not module-wide.
            "src/item.rs": """
                #[allow(dead_code)]
                struct Scoped;
                const TEXT: &str = "#![allow(dead_code)]";
                fn local() {
                    #![allow(dead_code)]
                    struct Local;
                }
            """,
            "src/clean.rs": "",
        })
        exceptions = {"src/clean.rs": "fixture"}
        with mock.patch.object(gate, "SILENCING_EXCEPTIONS", exceptions):
            found = paths(gate.Workspace(root).silencing(), "silencing")
        self.assertEqual(
            found,
            [
                "src/clean.rs",
                "src/combining.rs",
                "src/inner.rs",
                "src/lib.rs",
                "src/nested.rs",
                "src/tests.rs",
                "src/unicode.rs",
            ],
        )


class CrateTests(unittest.TestCase):
    def test_members_match_the_approved_list_and_inherit_lints(self):
        root = workspace({
            "Cargo.toml": '[workspace]\nmembers = ["crates/a", "crates/new"]\n\n'
            + PACKAGE.format(name="root"),
            "crates/a/Cargo.toml": PACKAGE.format(name="a"),
            "crates/new/Cargo.toml": '[package]\nname = "new"\n',
        })
        approved = frozenset({"crates/a", "crates/gone"})
        with mock.patch.object(gate, "APPROVED_CRATES", approved):
            found = paths(gate.Workspace(root).crates(), "crates")
        self.assertEqual(found, ["crates/gone", "crates/new", "crates/new/Cargo.toml"])



class HttpClientTests(unittest.TestCase):
    def test_rejects_client_builder_outside_allowlist_like_past_daemon_probe(self):
        # Mirrors crates/reiclaw-runtime/src/daemon/mod.rs before the reuse fix:
        # a gateway health probe built reqwest::Client::builder() on every call.
        root = workspace({
            "Cargo.toml": '[workspace]\nmembers = ["crates/app", "crates/reiclaw-http"]\n\n'
            + PACKAGE.format(name="root"),
            "crates/app/Cargo.toml": PACKAGE.format(name="app"),
            "crates/app/src/lib.rs": """
                async fn probe() {
                    let _ = reqwest::Client::builder()
                        .timeout(std::time::Duration::from_millis(500))
                        .build();
                }
            """,
            "crates/reiclaw-http/Cargo.toml": PACKAGE.format(name="reiclaw-http"),
            "crates/reiclaw-http/src/lib.rs": """
                pub fn build() {
                    let _ = reqwest::Client::builder().build();
                }
            """,
        })
        allow = {
            "crates/reiclaw-http/": "owns RuntimeProxyClientSlot and the keyed proxy client cache"
        }
        with mock.patch.object(gate, "HTTP_CLIENT_BUILD_ALLOWLIST", allow):
            with mock.patch.object(
                gate, "APPROVED_CRATES", frozenset({"crates/app", "crates/reiclaw-http"})
            ):
                found = [
                    (v.path, v.message)
                    for v in gate.Workspace(root).http_clients()
                    if v.check == "http_clients"
                ]
        self.assertEqual([path for path, _ in found], ["crates/app/src/lib.rs"])
        self.assertIn("RuntimeProxyClientSlot", found[0][1])

    def test_allowlisted_http_crate_may_build_clients(self):
        root = workspace({
            "Cargo.toml": '[workspace]\nmembers = ["crates/reiclaw-http"]\n\n'
            + PACKAGE.format(name="root"),
            "crates/reiclaw-http/Cargo.toml": PACKAGE.format(name="reiclaw-http"),
            "crates/reiclaw-http/src/lib.rs": "fn f() { let _ = reqwest::Client::new(); }\n",
        })
        allow = {
            "crates/reiclaw-http/": "owns RuntimeProxyClientSlot and the keyed proxy client cache"
        }
        with mock.patch.object(gate, "HTTP_CLIENT_BUILD_ALLOWLIST", allow):
            with mock.patch.object(gate, "APPROVED_CRATES", frozenset({"crates/reiclaw-http"})):
                found = paths(gate.Workspace(root).http_clients(), "http_clients")
        self.assertEqual(found, [])

if __name__ == "__main__":
    unittest.main()
