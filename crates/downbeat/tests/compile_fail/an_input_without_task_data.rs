use downbeat::prelude::*;

/// Serde only, as a type from another crate is.
#[derive(Serialize, Deserialize)]
struct Order {
    id: u32,
}

#[task]
async fn places(_run: Run, order: Order) -> TaskResult<u32> {
    Ok(order.id)
}

fn main() {}
