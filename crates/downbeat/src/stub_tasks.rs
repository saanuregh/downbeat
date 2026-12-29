//! Tasks for unit tests that build a definition: they do nothing, and only their names, inputs and
//! outputs matter.

/// Unit structs that are tasks, each `name: Input => Output`. Any may be a link's only parent whose output
/// is not handed over.
macro_rules! stub_tasks {
    ($($task:ident: $input:ty => $output:ty),+ $(,)?) => {$(
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy)]
        struct $task;
        impl crate::task::Task for $task {
            type Input = $input;
            type Output = $output;
            const NAME: &'static str = stringify!($task);
        }
        impl crate::task::RunsWith<()> for $task {
            fn spec(_: &std::sync::Arc<crate::state::LazyState<()>>) -> crate::task::TaskSpec {
                let does_nothing = std::sync::Arc::new(|_, _| Box::pin(async { Ok(serde_json::Value::Null) }) as _);
                crate::task::TaskSpec::function::<Self>(None, does_nothing).supports_dry_run()
            }
        }
        impl crate::task::SupportsDryRun for $task {}
        impl crate::pipeline::Parents<()> for $task {
            fn into_link(self) -> crate::pipeline::LinkSpec {
                crate::pipeline::one_parent_ignored(<Self as crate::task::Task>::NAME)
            }
        }
    )+};
}
