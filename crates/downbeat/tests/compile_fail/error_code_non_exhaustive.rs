use downbeat::rpc::types::ErrorCode;

fn label(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::BadRequest => "bad_request",
        ErrorCode::Unauthenticated => "unauthenticated",
        ErrorCode::Forbidden => "forbidden",
        ErrorCode::NotFound => "not_found",
        ErrorCode::Conflict => "conflict",
        ErrorCode::TooLarge => "too_large",
        ErrorCode::BadInput => "bad_input",
        ErrorCode::Internal => "internal",
        ErrorCode::RuleFailed => "rule_failed",
        ErrorCode::Database => "database",
        ErrorCode::Unknown => "unknown",
    }
}

fn main() {
    let _ = label(ErrorCode::BadRequest);
}
