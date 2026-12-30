//! HOPR amounts in wei.

use alloy_primitives::{U256, utils::format_ether};

pub const HOPR: u128 = 10_u128.pow(18);

/// Formats wei as HOPR with at most four decimals and no trailing zeros.
pub fn hopr(wei: U256) -> String {
    let full = format_ether(wei);
    let (int, frac) = full.split_once('.').unwrap_or((&full, ""));
    let frac = frac.get(..4).unwrap_or(frac).trim_end_matches('0');
    if frac.is_empty() {
        int.to_owned()
    } else {
        format!("{int}.{frac}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_short() {
        assert_eq!(hopr(U256::from(12 * HOPR / 10)), "1.2");
        assert_eq!(hopr(U256::from(1000 * HOPR)), "1000");
        assert_eq!(hopr(U256::from(HOPR - 1)), "0.9999");
    }
}
