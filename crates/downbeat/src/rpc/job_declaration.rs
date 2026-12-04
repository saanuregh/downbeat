//! [`JobDeclaration`]: a job's name and input type, declared where programs that start it can share it.

/// A job a program outside the product's binary may start, named with its input type, so the
/// compiler checks what is sent. Declare them with [`declare_job!`](crate::declare_job) in a small crate the product's
/// services share; the server still checks every input against the job's real type.
pub trait JobDeclaration: Copy {
    type Input: serde::Serialize;
    const NAME: &'static str;
}

/// Declares a job's name and input type for programs that start it through the RPC:
/// `declare_job!(pub send_report: ReportRequest);`.
#[macro_export]
macro_rules! declare_job {
    ($vis:vis $name:ident: $input:ty) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis struct $name;

        impl $crate::rpc::JobDeclaration for $name {
            type Input = $input;
            const NAME: &'static str = stringify!($name);
        }
    };
}
