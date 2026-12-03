//! `hfcore_py`: PyO3 bindings of the Rust modem core, for running the desktop pytest suite
//! on it (see README.md and hfcore_swap.py). Argument and return types follow the Python
//! functions they replace: numpy arrays in and out (float32 where Python returns float32),
//! plain tuples for structured results (the plugin builds the Python dataclasses from them).
use hfcore::audio::resample as rs;
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::{self as frames, DecodedFrame};
use hfcore::modem::ldpc::{LdpcCode, Rate};
use hfcore::modem::params::profile_by_id;
use hfcore::picture::fountain as fountain;
use hfcore::picture::transfer::{self as transfer, ImageHeader, TransferEvent};
use num_complex::Complex64;
use numpy::{IntoPyArray, PyArray1, PyReadonlyArray1};
use pyo3::exceptions::{PyIndexError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyList};

fn verr(e: String) -> PyErr {
    PyValueError::new_err(e)
}

fn rate_of(rate: &str) -> PyResult<Rate> {
    Rate::from_str(rate).ok_or_else(|| PyValueError::new_err(format!("unsupported LDPC rate {rate:?}")))
}

fn class_of(v: u8) -> PyResult<FrameClass> {
    FrameClass::from_u8(v).ok_or_else(|| PyValueError::new_err("bad frame class"))
}

// ------------------------------------------------------------------------------ LDPC

#[pyfunction]
fn ldpc_encode<'py>(py: Python<'py>, rate: &str, info: PyReadonlyArray1<'py, u8>) -> PyResult<Bound<'py, PyArray1<u8>>> {
    let code = LdpcCode::get(rate_of(rate)?);
    let info = info.as_slice()?;
    if info.len() != code.k() {
        return Err(PyValueError::new_err(format!("info must have shape ({},)", code.k())));
    }
    Ok(code.encode(info).into_pyarray(py))
}

#[pyfunction]
fn ldpc_decode<'py>(
    py: Python<'py>,
    rate: &str,
    llr: PyReadonlyArray1<'py, f64>,
    max_iter: usize,
) -> PyResult<(Bound<'py, PyArray1<u8>>, bool)> {
    let code = LdpcCode::get(rate_of(rate)?);
    let llr = llr.as_slice()?;
    if llr.len() != code.n() {
        return Err(PyValueError::new_err(format!("llr must have shape ({},)", code.n())));
    }
    let (bits, ok) = code.decode(llr, max_iter);
    Ok((bits.into_pyarray(py), ok))
}

// ------------------------------------------------------------------------------ frames

/// float32 waveform of one frame (Python's `build_frame` returns float32).
#[pyfunction]
fn build_frame<'py>(
    py: Python<'py>,
    profile_id: u8,
    frame_class: u8,
    payloads: Vec<Vec<u8>>,
    center_hz: f64,
) -> PyResult<Bound<'py, PyArray1<f32>>> {
    let profile = profile_by_id(profile_id).ok_or_else(|| PyValueError::new_err("unknown profile"))?;
    let w = frames::build_frame(profile, class_of(frame_class)?, &payloads, center_hz).map_err(verr)?;
    Ok(w.into_iter().map(|v| v as f32).collect::<Vec<f32>>().into_pyarray(py))
}

type FrameTuple<'py> = (u8, u8, Vec<Option<Bound<'py, PyBytes>>>, f64, f64, i64, Bound<'py, PyArray1<Complex64>>);

fn frames_to_py<'py>(py: Python<'py>, fs: Vec<DecodedFrame>) -> Vec<FrameTuple<'py>> {
    fs.into_iter()
        .map(|f| {
            let payloads = f.payloads.iter().map(|p| p.as_ref().map(|b| PyBytes::new(py, b))).collect();
            (f.profile.id, f.class as u8, payloads, f.snr_db, f.freq_offset_hz, f.start_sample, f.cells.into_pyarray(py))
        })
        .collect()
}

#[pyclass]
struct FrameReceiver {
    inner: frames::FrameReceiver,
}

#[pymethods]
impl FrameReceiver {
    #[new]
    fn new(center_hz: f64) -> Self {
        FrameReceiver { inner: frames::FrameReceiver::new(center_hz) }
    }

    fn buffered_samples(&self) -> usize {
        self.inner.buffered_samples()
    }

    /// (profile_id, class, payloads, snr_db, freq_offset_hz, start_sample, cells) per frame.
    fn feed<'py>(&mut self, py: Python<'py>, x: PyReadonlyArray1<'py, f64>) -> PyResult<Vec<FrameTuple<'py>>> {
        let fs = self.inner.feed(x.as_slice()?);
        Ok(frames_to_py(py, fs))
    }

    fn flush<'py>(&mut self, py: Python<'py>) -> Vec<FrameTuple<'py>> {
        let fs = self.inner.flush();
        frames_to_py(py, fs)
    }
}

// ------------------------------------------------------------------------------ resample

#[pyfunction]
fn to_modem_rate<'py>(py: Python<'py>, x: PyReadonlyArray1<'py, f64>, rate: u32) -> PyResult<Bound<'py, PyArray1<f32>>> {
    let y = if rate == rs::FS { x.as_slice()?.to_vec() } else { rs::to_modem_rate(x.as_slice()?, rate) };
    Ok(y.into_iter().map(|v| v as f32).collect::<Vec<f32>>().into_pyarray(py))
}

#[pyfunction]
fn from_modem_rate<'py>(py: Python<'py>, x: PyReadonlyArray1<'py, f64>, rate: u32) -> PyResult<Bound<'py, PyArray1<f32>>> {
    let y = if rate == rs::FS { x.as_slice()?.to_vec() } else { rs::from_modem_rate(x.as_slice()?, rate) };
    Ok(y.into_iter().map(|v| v as f32).collect::<Vec<f32>>().into_pyarray(py))
}

#[pyclass]
struct StreamingDecimator {
    inner: rs::StreamingDecimator,
}

#[pymethods]
impl StreamingDecimator {
    #[new]
    fn new(rate_in: u32) -> PyResult<Self> {
        if rate_in == 0 || rate_in % rs::FS != 0 {
            return Err(PyValueError::new_err(format!("input rate must be a multiple of {} Hz, not {rate_in}", rs::FS)));
        }
        Ok(StreamingDecimator { inner: rs::StreamingDecimator::new(rate_in) })
    }

    fn process<'py>(&mut self, py: Python<'py>, x: PyReadonlyArray1<'py, f64>) -> PyResult<Bound<'py, PyArray1<f32>>> {
        let y = self.inner.process(x.as_slice()?);
        Ok(y.into_iter().map(|v| v as f32).collect::<Vec<f32>>().into_pyarray(py))
    }
}

// ------------------------------------------------------------------------------ fountain

#[pyclass]
struct FountainEncoder {
    inner: fountain::FountainEncoder,
}

#[pymethods]
impl FountainEncoder {
    #[new]
    fn new(data: &[u8], symbol_size: usize) -> PyResult<Self> {
        Ok(FountainEncoder { inner: fountain::FountainEncoder::new(data, symbol_size).map_err(verr)? })
    }

    #[getter]
    fn k(&self) -> usize {
        self.inner.k()
    }

    #[getter]
    fn pool_size(&self) -> usize {
        self.inner.pool_size()
    }

    fn packet<'py>(&mut self, py: Python<'py>, order: usize) -> PyResult<Bound<'py, PyBytes>> {
        if order >= self.inner.pool_size() {
            return Err(PyIndexError::new_err(order));
        }
        Ok(PyBytes::new(py, &self.inner.packet(order).map_err(verr)?))
    }
}

#[pyclass]
struct FountainDecoder {
    inner: fountain::FountainDecoder,
}

#[pymethods]
impl FountainDecoder {
    #[new]
    fn new(transfer_length: usize, symbol_size: usize) -> PyResult<Self> {
        Ok(FountainDecoder { inner: fountain::FountainDecoder::new(transfer_length, symbol_size).map_err(verr)? })
    }

    #[getter]
    fn received(&self) -> usize {
        self.inner.received()
    }

    fn add<'py>(&mut self, py: Python<'py>, packet: &[u8]) -> Option<Bound<'py, PyBytes>> {
        self.inner.add(packet).map(|b| PyBytes::new(py, &b))
    }
}

// ------------------------------------------------------------------------------ transfer

/// (from_call, to_call, transfer_id, profile_id, width, height, length, strip_index, strip_count)
type HeaderTuple = (String, String, u8, u8, u16, u16, u32, u8, u8);

fn header_from(t: HeaderTuple) -> ImageHeader {
    ImageHeader {
        from_call: t.0,
        to_call: t.1,
        transfer_id: t.2,
        profile_id: t.3,
        width: t.4,
        height: t.5,
        length: t.6,
        strip_index: t.7,
        strip_count: t.8,
    }
}

fn header_to(h: &ImageHeader) -> HeaderTuple {
    (
        h.from_call.clone(),
        h.to_call.clone(),
        h.transfer_id,
        h.profile_id,
        h.width,
        h.height,
        h.length,
        h.strip_index,
        h.strip_count,
    )
}

/// -> [(frame_class, [packet bytes, ...]), ...]
#[pyfunction]
fn plan_broadcast<'py>(
    py: Python<'py>,
    image: &[u8],
    header: HeaderTuple,
    redundancy: f64,
) -> PyResult<Vec<(u8, Vec<Bound<'py, PyBytes>>)>> {
    let plan = transfer::plan_broadcast(image, &header_from(header), redundancy).map_err(verr)?;
    Ok(plan
        .into_iter()
        .map(|(fc, pkts)| (fc as u8, pkts.iter().map(|p| PyBytes::new(py, p)).collect()))
        .collect())
}

#[pyfunction]
fn estimate_airtime_s(n_bytes: usize, header: HeaderTuple, redundancy: f64) -> PyResult<f64> {
    transfer::estimate_airtime_s(n_bytes, &header_from(header), redundancy).map_err(verr)
}

#[pyclass]
struct TransferReceiver {
    inner: transfer::TransferReceiver,
}

#[pymethods]
impl TransferReceiver {
    #[new]
    fn new(expire_frames: u64) -> Self {
        TransferReceiver { inner: transfer::TransferReceiver::new(expire_frames) }
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn forget(&mut self, from_call: &str, transfer_id: u8) {
        self.inner.forget(from_call, transfer_id);
    }

    /// Events as tuples: ("header", header) | ("progress", tid, received, k) |
    /// ("complete", tid, header, webp) | ("conflict", tid, [call, call]).
    #[allow(clippy::too_many_arguments)]
    fn add_frame<'py>(
        &mut self,
        py: Python<'py>,
        profile_id: u8,
        frame_class: u8,
        payloads: Vec<Option<Vec<u8>>>,
        snr_db: f64,
        freq_offset_hz: f64,
        start_sample: i64,
    ) -> PyResult<Bound<'py, PyList>> {
        let profile = profile_by_id(profile_id).ok_or_else(|| PyValueError::new_err("unknown profile"))?;
        let f = DecodedFrame {
            profile,
            class: class_of(frame_class)?,
            payloads,
            snr_db,
            freq_offset_hz,
            start_sample,
            cells: Vec::new(),
        };
        let out = PyList::empty(py);
        for ev in self.inner.add_frame(&f) {
            let item = match ev {
                TransferEvent::HeaderReceived(h) => ("header", header_to(&h)).into_pyobject(py)?.into_any(),
                TransferEvent::Progress { transfer_id, received, k } => {
                    ("progress", transfer_id, received, k).into_pyobject(py)?.into_any()
                }
                TransferEvent::ImageComplete { transfer_id, header, webp } => {
                    ("complete", transfer_id, header_to(&header), PyBytes::new(py, &webp)).into_pyobject(py)?.into_any()
                }
                TransferEvent::TransferConflict { transfer_id, calls } => {
                    ("conflict", transfer_id, vec![calls.0, calls.1]).into_pyobject(py)?.into_any()
                }
            };
            out.append(item)?;
        }
        Ok(out)
    }
}

#[pymodule]
fn hfcore_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(ldpc_encode, m)?)?;
    m.add_function(wrap_pyfunction!(ldpc_decode, m)?)?;
    m.add_function(wrap_pyfunction!(build_frame, m)?)?;
    m.add_function(wrap_pyfunction!(to_modem_rate, m)?)?;
    m.add_function(wrap_pyfunction!(from_modem_rate, m)?)?;
    m.add_function(wrap_pyfunction!(plan_broadcast, m)?)?;
    m.add_function(wrap_pyfunction!(estimate_airtime_s, m)?)?;
    m.add_class::<FrameReceiver>()?;
    m.add_class::<StreamingDecimator>()?;
    m.add_class::<FountainEncoder>()?;
    m.add_class::<FountainDecoder>()?;
    m.add_class::<TransferReceiver>()?;
    Ok(())
}
