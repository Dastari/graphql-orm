use crate::ui;

#[test]
#[cfg(all(feature = "postgres", feature = "spatial"))]
fn spatial_field_requires_geojson_value() {
    let t = ui::test_cases();
    t.compile_fail("tests/ui/spatial_non_geojson_type.rs");
}

#[test]
#[cfg(feature = "postgres")]
fn postgres_spatial_field_requires_explicit_spatial_feature() {
    let t = ui::test_cases();
    let fixture = "tests/ui/spatial_postgres_backend.rs";
    if cfg!(feature = "spatial") {
        t.pass(fixture);
    } else {
        t.compile_fail(fixture);
    }
}

#[test]
#[cfg(feature = "sqlite")]
fn sqlite_spatial_field_is_accepted() {
    let t = ui::test_cases();
    let fixture = "tests/ui/spatial_sqlite_backend.rs";
    if cfg!(feature = "spatial") {
        t.pass(fixture);
    } else {
        t.compile_fail(fixture);
    }
}

#[test]
#[cfg(feature = "_mssql")]
fn mssql_spatial_field_is_rejected() {
    let t = ui::test_cases();
    t.compile_fail("tests/ui/spatial_mssql_backend.rs");
}
