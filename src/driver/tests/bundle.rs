use super::*;
use std::path::PathBuf;

/// The bundle vitri writes for `dimacs` under the request `request`, in a
/// directory of this test process named `name`.
fn bundle_of(dimacs: &str, request: &str, name: &str) -> PathBuf {
    let dir = crate::test_support::temp_path(&format!("bundle_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let request = vitri::request::Request::from_json(request).unwrap();
    vitri::request::prepare(dimacs.as_bytes(), &request).unwrap().write_to_dir(&dir).unwrap();
    dir
}

/// Two components, `{1, 2}` and `{3, 4}`, kept as they are.
const TWO_COMPONENTS: &str = "p cnf 4 2\n1 2 0\n3 -4 0\n";
const AS_IS: &str = r#"{"mode": "mc", "simplify": false, "arjun": false}"#;

fn input_error(result: Result<Bundle, Error>) -> String {
    match result {
        Err(Error::Input(message)) => message,
        Err(other) => panic!("expected an input error, got {other:?}"),
        Ok(_) => panic!("expected an input error, got a bundle"),
    }
}

#[test]
fn a_bundle_reads_back_with_a_tree_per_component() {
    let dir = bundle_of(TWO_COMPONENTS, AS_IS, "components");
    let bundle = read_bundle(&dir).unwrap();
    assert_eq!(bundle.reduced.num_vars(), 4);
    assert_eq!(bundle.record.mode, vitri::cnf::Mode::Mc);
    let FrontendVtree::Built(built) = bundle.vtree else { panic!("an unsettled bundle has a vtree") };
    let components = built.components.expect("two components, each with its tree");
    let mut vars: Vec<Vec<u32>> =
        components.iter().map(|c| c.component.local_to_global.iter().map(|v| v.0).collect()).collect();
    vars.sort();
    assert_eq!(vars, [[1, 2], [3, 4]]);
    assert!(components.iter().all(|c| c.component.clause_indices.len() == 1));
}

#[test]
fn a_settled_bundle_has_no_tree_to_read() {
    let unsat = bundle_of("p cnf 1 2\n1 0\n-1 0\n", r#"{"mode": "mc"}"#, "unsat");
    assert!(matches!(read_bundle(&unsat).unwrap().vtree, FrontendVtree::Refuted));
    let resolved = bundle_of("p cnf 2 2\n1 0\n2 0\n", r#"{"mode": "mc"}"#, "resolved");
    assert!(matches!(read_bundle(&resolved).unwrap().vtree, FrontendVtree::FullyResolved));
}

#[test]
fn a_record_for_another_formula_is_refused() {
    let dir = bundle_of(TWO_COMPONENTS, AS_IS, "var_count");
    std::fs::write(dir.join("reduced.cnf"), "p cnf 5 2\n1 2 0\n3 -4 0\n").unwrap();
    let message = input_error(read_bundle(&dir));
    assert!(message.contains("describes 4 reduced variables"), "{message}");
}

#[test]
fn a_vtree_over_other_variables_is_refused() {
    let dir = bundle_of(TWO_COMPONENTS, AS_IS, "vtree_leaves");
    std::fs::write(dir.join("vtree.vtree"), "vtree 3\nL 0 1\nL 2 2\nI 1 0 2\n").unwrap();
    let message = input_error(read_bundle(&dir));
    assert!(message.contains("vtree.vtree does not fit reduced.cnf"), "{message}");
}

#[test]
fn a_missing_vtree_is_refused_by_name() {
    let dir = bundle_of(TWO_COMPONENTS, AS_IS, "no_vtree");
    std::fs::remove_file(dir.join("vtree.vtree")).unwrap();
    let message = input_error(read_bundle(&dir));
    assert!(message.contains("could not open") && message.contains("vtree.vtree"), "{message}");
}

#[test]
fn a_record_vitri_does_not_know_is_refused() {
    let dir = bundle_of(TWO_COMPONENTS, AS_IS, "format_tag");
    let record = std::fs::read_to_string(dir.join("preprocess.json")).unwrap();
    std::fs::write(dir.join("preprocess.json"), record.replace("vitri-preprocess-v1", "vitri-preprocess-v0")).unwrap();
    let message = input_error(read_bundle(&dir));
    assert!(message.contains("could not read") && message.contains("preprocess.json"), "{message}");
}

#[test]
fn the_mode_is_the_bundles_and_another_is_refused() {
    let dir = bundle_of(TWO_COMPONENTS, AS_IS, "mode");
    let record = read_bundle(&dir).unwrap().record;
    assert_eq!(bundle_mode(None, &record).unwrap(), Mode::Mc);
    assert_eq!(bundle_mode(Some(Mode::Mc), &record).unwrap(), Mode::Mc);
    let error = bundle_mode(Some(Mode::Wmc), &record).unwrap_err();
    assert!(matches!(&error, Error::Usage(message) if message.contains("contradicts the bundle")), "{error:?}");
}

#[test]
fn a_bundle_of_every_mode_reads_back() {
    let show = "c p show 1 3 0\n";
    let weights = "c p weight 1 0.3 0\nc p weight -3 0.6 0\n";
    let both = format!("{show}{weights}");
    for (mode, lines) in [("mc", ""), ("wmc", weights), ("pmc", show), ("pwmc", &both), ("compile", weights)] {
        let dimacs = format!("p cnf 4 2\n{lines}1 2 0\n3 -4 0\n");
        let dir = bundle_of(&dimacs, &format!(r#"{{"mode": "{mode}"}}"#), &format!("every_{mode}"));
        if let Err(error) = read_bundle(&dir) {
            panic!("mode {mode}: {error:?}");
        }
    }
}

#[test]
fn a_header_line_the_record_does_not_describe_is_refused() {
    for (name, line, named) in [
        ("track", "c t wmc\n", "a `c t wmc` line for a bundle of mode mc"),
        ("show", "c p show 1 0\n", "a `c p show` line"),
        ("weights", "c p weight 1 0.3 0\n", "`c p weight` lines"),
    ] {
        let dir = bundle_of(TWO_COMPONENTS, AS_IS, &format!("header_{name}"));
        let reduced = std::fs::read_to_string(dir.join("reduced.cnf")).unwrap();
        std::fs::write(dir.join("reduced.cnf"), format!("{reduced}{line}")).unwrap();
        let message = input_error(read_bundle(&dir));
        assert!(message.contains(named) && message.contains("preprocess.json"), "{message}");
    }
}

/// A change to a record's JSON, named for the directory of its bundle.
type RecordEdit = (&'static str, fn(&mut serde_json::Value));

/// `dir`'s `preprocess.json` with `edit` applied to its JSON.
fn edit_record(dir: &std::path::Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = dir.join("preprocess.json");
    let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut record);
    std::fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();
}

/// Run the bundle in `dir` through the library's `count` and expect it
/// refused as input; a panic fails the test.
fn refused_as_input(dir: &std::path::Path) {
    match crate::count(dir, None, &crate::Limits::default()) {
        Err(Error::Input(_)) => {}
        other => panic!("expected an input error, got {:?}", other.map(|answer| answer.count().clone())),
    }
}

/// A compile record whose original map does not fit `reduced.cnf` is refused
/// as input, not read past its end: a literal that names no reduced variable,
/// a reduced variable no original maps to, a map shorter than the original.
#[test]
fn a_compile_map_that_does_not_fit_the_reduced_formula_is_refused() {
    let edits: [RecordEdit; 4] = [
        ("past_the_end", |record| record["original_to_reduced_dimacs"][0] = serde_json::json!(9)),
        ("zero", |record| record["original_to_reduced_dimacs"][0] = serde_json::json!(0)),
        ("unvalued", |record| record["original_to_reduced_dimacs"][0] = serde_json::json!(2)),
        ("short", |record| record["original_num_vars"] = serde_json::json!(5)),
    ];
    for (name, edit) in edits {
        let dir = bundle_of(TWO_COMPONENTS, r#"{"mode": "compile", "simplify": false}"#, &format!("map_{name}"));
        edit_record(&dir, edit);
        refused_as_input(&dir);
    }
}

/// A weighted record whose lift or a reduced weight is not a rational is
/// refused as input.
#[test]
fn a_weighted_record_with_an_unreadable_rational_is_refused() {
    let dimacs = "p cnf 4 2\nc p weight 1 0.3 0\n1 2 0\n3 -4 0\n";
    let edits: [RecordEdit; 2] = [
        ("lift", |record| record["weight_lift"] = serde_json::json!("not a number")),
        ("weight", |record| record["reduced_weights"][0]["weight"] = serde_json::json!("three")),
    ];
    for (name, edit) in edits {
        let dir = bundle_of(dimacs, r#"{"mode": "wmc", "simplify": false, "arjun": false}"#, &format!("rational_{name}"));
        edit_record(&dir, edit);
        refused_as_input(&dir);
    }
}
