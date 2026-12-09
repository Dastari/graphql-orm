use super::echoed_model_matches;

#[test]
fn only_the_requested_model_or_its_dated_snapshot_matches() {
    for (requested, echoed) in [
        ("model-a", "model-a"),
        ("model-a", "model-a-20250101"),
        ("model-a", "model-a-2025-01-01"),
        ("model-a-latest", "model-a-20250101"),
        ("model-a-latest", "model-a-latest"),
        ("model-a-20250101", "model-a-20250101"),
    ] {
        assert!(
            echoed_model_matches(requested, echoed),
            "{requested} {echoed}"
        );
    }
    for (requested, echoed) in [
        ("model-a", "model-b"),
        ("model-a", "model-ab"),
        ("model-a", "model-a-2025010"),
        ("model-a", "model-a-202501011"),
        ("model-a", "model-a-2025_01_01"),
        ("model-a", "model-a-20250101-mini"),
        ("model-a", "model-a-mini-20250101"),
        ("model-a", "model-a20250101"),
        ("model-a", ""),
        ("model-a-20250101", "model-a-20250202"),
        ("model-a-latest", "model-b-20250101"),
        ("-latest", "-20250101"),
        ("", ""),
    ] {
        assert!(
            !echoed_model_matches(requested, echoed),
            "{requested} {echoed}"
        );
    }
}
