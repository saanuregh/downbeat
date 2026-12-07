//! The macros refuse a task or program whose signature the engine cannot call, at compile time.

#[test]
fn bad_task_signatures_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/compile_fail/*.rs");
}
