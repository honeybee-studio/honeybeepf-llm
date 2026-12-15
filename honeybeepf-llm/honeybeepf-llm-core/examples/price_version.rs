//! Prints the version the agent gives a price table file, after the checks the agent runs when it loads one.
//! Usage: `cargo run -p honeybeepf-llm-core --example price_version -- <prices.json>`

use honeybeepf_llm_core::pricing::PriceTable;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: price_version <prices.json>")?;
    let table = PriceTable::from_json(&std::fs::read_to_string(path)?)?;
    println!("{}", table.version());
    Ok(())
}
