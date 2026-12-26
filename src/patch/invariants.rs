use crate::patch::StagedFile;

pub fn check_staged_invariants(staged: &[StagedFile]) -> Vec<String> {
    let mut errors = Vec::new();
    for f in staged {
        if has_new_conflict_markers(&f.old_text, &f.new_text) {
            errors.push(format!("{}: unresolved merge conflict marker introduced", f.rel_path));
        }
        let old_tests = count_test_markers(&f.old_text);
        let new_tests = count_test_markers(&f.new_text);
        if new_tests < old_tests {
            errors.push(format!(
                "{}: edit removes existing test(s) ({old_tests} -> {new_tests})",
                f.rel_path
            ));
        }
        if introduces_stub(&f.old_text, &f.new_text) {
            errors.push(format!("{}: edit introduces placeholder stub", f.rel_path));
        }
    }
    errors
}

fn has_new_conflict_markers(old_text: &str, new_text: &str) -> bool {
    let count_markers = |s: &str| {
        s.lines()
            .filter(|l| {
                let t = l.trim_start();
                t.starts_with("<<<<<<< ") || t.starts_with(">>>>>>> ")
            })
            .count()
    };
    count_markers(new_text) > count_markers(old_text)
}

fn count_test_markers(src: &str) -> usize {
    src.lines()
        .filter(|l| {
            let t = l.trim_start();
            t == "#[test]"
                || t.starts_with("#[tokio::test")
                || t.starts_with("def test_")
                || t.starts_with("async def test_")
                || t.starts_with("func test_")
                || t.starts_with("TEST(")
                || t.starts_with("TEST_F(")
        })
        .count()
}

fn introduces_stub(old_text: &str, new_text: &str) -> bool {
    let count_stub_tokens = |s: &str| {
        s.lines()
            .filter(|l| {
                let t = l.trim();
                t.contains("todo!(")
                    || t.contains("unimplemented!(")
                    || t.contains("NotImplementedError")
                    || t == "pass"
                    || t == "..."
            })
            .count()
    };
    let old_stubs = count_stub_tokens(old_text);
    let new_stubs = count_stub_tokens(new_text);
    if new_stubs <= old_stubs {
        return false;
    }
    let has_hard_stub = new_text.lines().any(|l| {
        let t = l.trim();
        (t.contains("todo!(") && !old_text.contains("todo!("))
            || (t.contains("unimplemented!(") && !old_text.contains("unimplemented!("))
            || (t.contains("NotImplementedError") && !old_text.contains("NotImplementedError"))
    });
    if has_hard_stub {
        return true;
    }
    let old_non_empty = old_text.lines().filter(|l| !l.trim().is_empty()).count();
    let new_non_empty = new_text.lines().filter(|l| !l.trim().is_empty()).count();
    new_non_empty + 3 <= old_non_empty
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn mk_staged(old_text: &str, new_text: &str) -> StagedFile {
        StagedFile {
            rel_path: "src/lib.rs".into(),
            abs_path: PathBuf::from("src/lib.rs"),
            old_text: old_text.into(),
            new_text: new_text.into(),
            normalized_indent: false,
        }
    }

    #[test]
    fn blocks_test_deletion_stubs_and_conflict_markers() {
        let old_rs = "pub fn f() -> i32 { 1 }\n#[test]\nfn t_one() { assert_eq!(f(), 1); }\n";
        let del_test = mk_staged(old_rs, "pub fn f() -> i32 { 2 }\n");
        assert!(check_staged_invariants(&[del_test]).iter().any(|e| e.contains("removes existing test")));

        let stub_rs = mk_staged("pub fn f() -> i32 {\n    let a = 1;\n    a + 1\n}\n", "pub fn f() -> i32 { todo!() }\n");
        assert!(check_staged_invariants(&[stub_rs]).iter().any(|e| e.contains("stub")));

        let conflict = mk_staged("a = 1\n", "<<<<<<< HEAD\na = 2\n>>>>>>> x\n");
        assert!(check_staged_invariants(&[conflict]).iter().any(|e| e.contains("conflict")));

        let md_heading = mk_staged("Title\n=======\n", "New Title\n=========\n");
        assert!(check_staged_invariants(&[md_heading]).is_empty());

        let valid = mk_staged(old_rs, "pub fn f() -> i32 { 2 }\n#[test]\nfn t_one() { assert_eq!(f(), 2); }\n");
        assert!(check_staged_invariants(&[valid]).is_empty());
    }
}
