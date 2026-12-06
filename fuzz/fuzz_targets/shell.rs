//! The shell command classifier, which reads model-written commands: any
//! input is classified without panicking; joining two commands that each end
//! cleanly with `;` is never less concerning than either part; and `eval` or a
//! computed command name always comes out `unknown`.
#![no_main]
use jackline_gateway::shell::{classify, reads_completely, worst, Class};
use libfuzzer_sys::fuzz_target;

fn class(s: &str) -> Class {
    worst(&classify(s))
        .map(|p| p.class)
        .unwrap_or(Class::ReadOnly)
}

/// A command that ends where it looks like it ends: it reads completely on
/// its own (no unclosed quote or parenthesis), with no comment that could
/// swallow what follows, no trailing backslash, and no here-document waiting
/// for a body.
fn ends_cleanly(s: &str) -> bool {
    reads_completely(s) && !s.contains('#') && !s.ends_with('\\') && !s.contains("<<")
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (a, b) = text.split_once('\u{1}').unwrap_or((&text, "ls"));

    let ca = class(a);
    let cb = class(b);

    if ends_cleanly(a) {
        let joined = class(&format!("{a}\n{b}"));
        assert!(
            joined >= ca && joined >= cb,
            "{a:?} then {b:?}: {joined:?} is less than {ca:?} / {cb:?}"
        );
    }
    if ends_cleanly(a) && !a.trim().is_empty() {
        assert_eq!(class(&format!("eval {a}")), Class::Unknown, "eval {a:?}");
        assert_eq!(class(&format!("$X {a}")), Class::Unknown, "$X {a:?}");
    }
});
