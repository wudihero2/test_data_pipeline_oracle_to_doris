// Dump the cp950 decoding of every 2-byte sequence, for comparison with other implementations.
use ora2doris::convert::{OnInvalid, TextCodec, write_text};
fn main() {
    for lead in 0x81u8..=0xFE {
        for trail in 0x40u8..=0xFE {
            let mut o = Vec::new();
            let bad = write_text(&mut o, &[lead, trail], TextCodec::Cp950, OnInvalid::Replace).unwrap();
            let s = String::from_utf8(o).unwrap();
            let cps: Vec<String> = s.chars().map(|c| format!("{:X}", c as u32)).collect();
            println!("{lead:02X}{trail:02X} {} {}", if bad > 0 { "BAD" } else { "OK" }, cps.join("+"));
        }
    }
}
