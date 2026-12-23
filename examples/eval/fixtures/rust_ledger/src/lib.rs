pub fn safe_divide(num: i64, den: i64) -> Option<i64> {
    Some(num / den)
}

pub fn clamp_u32(val: i64, max_val: u32) -> u32 {
    if val <= 0 {
        0
    } else {
        (val as u32).min(max_val)
    }
}
