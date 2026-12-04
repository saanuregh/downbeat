//! [`JobName`]: a job's name and input type, declared where programs that start it can share it.

/// A job a program outside the product's binary may start, named with its input type, so the
/// compiler checks what is sent. Declare them with [`job_name!`](crate::job_name) in a small crate the product's
/// services share; the scheduler still checks every input against the job's real type.
pub trait JobName: Copy {
    type Input: serde::Serialize;
    const NAME: &'static str;
}

/// Declares a job's name and input type for programs that start it through the RPC:
/// `job_name!(pub send_report: ReportRequest);`.
#[macro_export]
macro_rules! job_name {
    ($vis:vis $name:ident: $input:ty) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis struct $name;

        impl $crate::rpc::JobName for $name {
            type Input = $input;
            const NAME: &'static str = stringify!($name);
        }
    };
}
