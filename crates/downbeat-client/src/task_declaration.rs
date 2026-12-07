//! [`TaskDeclaration`]: a task's name and input type, declared where programs that start it can share it.

/// A task a program outside the product's binary may start, named with its input type, so the
/// compiler checks what is sent. Declare them with [`declare_task!`](crate::declare_task) in a small crate the product's
/// services share; the server still checks every input against the task's real type.
pub trait TaskDeclaration: Copy {
    /// The task's input type, as the service writes it.
    type Input: serde::Serialize;
    /// The task's name.
    const NAME: &'static str;
}

/// Declares a task's name and input type for programs that start it through the RPC:
/// `declare_task!(pub send_report: ReportRequest);`.
#[macro_export]
macro_rules! declare_task {
    ($vis:vis $name:ident: $input:ty) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis struct $name;

        impl $crate::TaskDeclaration for $name {
            type Input = $input;
            const NAME: &'static str = stringify!($name);
        }
    };
}
