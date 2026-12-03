//! Multiplicative block interleaver: input i goes to output (i*241) mod N.
const STRIDE: usize = 241;

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

fn perm(n: usize) -> Vec<usize> {
    assert_eq!(gcd(STRIDE, n), 1, "length {n} is not coprime with {STRIDE}");
    (0..n).map(|i| (i * STRIDE) % n).collect()
}

pub fn interleave<T: Copy + Default>(bits: &[T]) -> Vec<T> {
    let p = perm(bits.len());
    let mut out = vec![T::default(); bits.len()];
    for (i, &x) in bits.iter().enumerate() {
        out[p[i]] = x;
    }
    out
}

pub fn deinterleave<T: Copy>(x: &[T]) -> Vec<T> {
    perm(x.len()).iter().map(|&i| x[i]).collect()
}
