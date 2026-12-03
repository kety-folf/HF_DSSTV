//! Streaming FIR filter (scipy `lfilter(taps, 1.0, x, zi=...)`).

pub struct Fir {
    pub taps: Vec<f64>,
    /// The last `taps.len() - 1` input samples, oldest first.
    pub state: Vec<f64>,
    buf: Vec<f64>,
}

impl Fir {
    pub fn new(taps: Vec<f64>) -> Self {
        assert!(!taps.is_empty());
        let state = vec![0.0; taps.len() - 1];
        Fir { taps, state, buf: Vec::new() }
    }

    /// Filter `x`, keeping every output.
    pub fn process(&mut self, x: &[f64]) -> Vec<f64> {
        self.process_decimated(x, 0, 1)
    }

    /// Filter `x` but compute only outputs at indices `first, first + step, ...`
    /// (indices into this call's output). The state always advances over all of `x`.
    pub fn process_decimated(&mut self, x: &[f64], first: usize, step: usize) -> Vec<f64> {
        let l = self.taps.len();
        let h = l - 1;
        self.buf.clear();
        self.buf.extend_from_slice(&self.state);
        self.buf.extend_from_slice(x);
        let mut out = Vec::with_capacity(x.len().saturating_sub(first) / step + 1);
        let mut n = first;
        while n < x.len() {
            // y[n] = sum_k taps[k] * x[n - k]; x[n - k] sits at buf[n + h - k]
            let win = &self.buf[n..n + l];
            let acc: f64 = self.taps.iter().zip(win.iter().rev()).map(|(t, v)| t * v).sum();
            out.push(acc);
            n += step;
        }
        let total = self.buf.len();
        self.state.copy_from_slice(&self.buf[total - h..]);
        out
    }
}