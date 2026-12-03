//! A generic function calling its callable parameter.

pub fn apply<F: Fn(i64) -> i64>(f: F, x: i64) -> i64 {
    f(x)
}

pub fn negate(x: i64) -> i64 {
    -x
}
