//! `hfcore_py`: PyO3 bindings of the Rust modem core, for running the desktop pytest suite
//! on it (see README.md and hfcore_swap.py). Argument and return types follow the Python
//! functions they replace: numpy arrays in and out (float32 where Python returns float32),
//! plain tuples for structured results (the plugin builds the Python dataclasses from them).
use hfcore::audio::resample as rs;
use hfcore::link::control::{self as control, Connect};
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets;
use hfcore::session::actions::{Action, SessionEvent};
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::arq_receiver::ArqReceiver;
use hfcore::session::arq_sender::ArqSender;
use hfcore::session::profile_select::Family;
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

// ------------------------------------------------------------------------------ ARQ sessions

/// (from_call, to_call, session_id, attempt, max_profile_id)
type ConnectTuple = (String, String, u8, u8, u8);

/// Control messages cross the boundary as the raw packet bytes (what the Python side packs
/// with `pack_packet`); they are decoded here with the Rust wire format.
fn decode_control(packet: &[u8]) -> Option<control::ControlMessage> {
    packets::unpack(packet).and_then(|p| control::from_packet(&p))
}

/// Actions as plain tuples the plugin turns into the Python dataclasses:
/// ("transmit", tx_id, cw_id, busy, [(profile_id, class, [packet, ...]), ...])
/// ("set_timer", name, delay_s) | ("cancel_timer", name)
/// ("notify", "state_changed", state, detail) | ("notify", "progress", received, needed)
/// ("notify", "completed", header) | ("notify", "failed", reason)
fn action_to_py<'py>(py: Python<'py>, a: &Action) -> PyResult<Bound<'py, PyAny>> {
    Ok(match a {
        Action::Transmit(t) => {
            let frames: Vec<(u8, u8, Vec<Bound<'py, PyBytes>>)> = t
                .frames
                .iter()
                .map(|(pid, fc, pk)| (*pid, *fc as u8, pk.iter().map(|p| PyBytes::new(py, p)).collect()))
                .collect();
            ("transmit", t.tx_id, t.cw_id, t.needs_busy_check, frames).into_pyobject(py)?.into_any()
        }
        Action::SetTimer { name, delay_s } => ("set_timer", name.clone(), *delay_s).into_pyobject(py)?.into_any(),
        Action::CancelTimer { name } => ("cancel_timer", name.clone()).into_pyobject(py)?.into_any(),
        Action::Notify(ev) => match ev {
            SessionEvent::StateChanged { state, detail } => {
                ("notify", "state_changed", state.clone(), detail.clone()).into_pyobject(py)?.into_any()
            }
            SessionEvent::Progress { received, needed } => {
                ("notify", "progress", *received, *needed).into_pyobject(py)?.into_any()
            }
            SessionEvent::Completed { header } => {
                ("notify", "completed", header_to(header)).into_pyobject(py)?.into_any()
            }
            SessionEvent::Failed { reason } => ("notify", "failed", reason.clone()).into_pyobject(py)?.into_any(),
        },
    })
}

fn actions_py<'py>(py: Python<'py>, acts: &[Action]) -> PyResult<Vec<Bound<'py, PyAny>>> {
    acts.iter().map(|a| action_to_py(py, a)).collect()
}

#[pyclass(name = "ArqSender")]
struct ArqSenderPy {
    inner: ArqSender,
}

#[pymethods]
impl ArqSenderPy {
    #[new]
    #[pyo3(signature = (my_call, their_call, session_id, image, header, family_b = true))]
    fn new(
        my_call: &str,
        their_call: &str,
        session_id: u8,
        image: &[u8],
        header: HeaderTuple,
        family_b: bool,
    ) -> PyResult<Self> {
        let family = if family_b { Family::B } else { Family::A };
        let inner = ArqSender::new(my_call, their_call, session_id, image, header_from(header), ArqConfig::default(), family)
            .map_err(verr)?;
        Ok(ArqSenderPy { inner })
    }

    fn start<'py>(&mut self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.start())
    }

    fn on_tx_done<'py>(&mut self, py: Python<'py>, tx_id: u32) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.on_tx_done(tx_id))
    }

    fn on_timer<'py>(&mut self, py: Python<'py>, name: &str) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.on_timer(name))
    }

    fn on_control<'py>(&mut self, py: Python<'py>, packet: &[u8], snr_db: f64) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let acts = match decode_control(packet) {
            Some(m) => self.inner.on_control(&m, snr_db),
            None => Vec::new(),
        };
        actions_py(py, &acts)
    }

    fn abort<'py>(&mut self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.abort())
    }

    #[getter]
    fn state(&self) -> &'static str {
        self.inner.state().name()
    }

    #[getter]
    fn pending_tx_id(&self) -> Option<u32> {
        self.inner.pending_tx_id()
    }

    #[getter]
    fn is_terminal(&self) -> bool {
        self.inner.is_terminal()
    }

    #[getter]
    fn attempt(&self) -> u32 {
        self.inner.attempt()
    }

    #[getter]
    fn missed_acks(&self) -> u32 {
        self.inner.missed_acks()
    }

    #[getter]
    fn packets_sent(&self) -> usize {
        self.inner.packets_sent()
    }

    #[getter]
    fn transfer_timeout_s(&self) -> f64 {
        self.inner.transfer_timeout_s()
    }

    #[getter]
    fn failure_reason(&self) -> Option<String> {
        self.inner.failure_reason().map(str::to_owned)
    }

    #[getter]
    fn profile_id(&self) -> Option<u8> {
        self.inner.profile().map(|p| p.id)
    }

    #[getter]
    fn header(&self) -> HeaderTuple {
        header_to(&self.inner.header())
    }
}

#[pyclass(name = "ArqReceiver")]
struct ArqReceiverPy {
    inner: ArqReceiver,
}

#[pymethods]
impl ArqReceiverPy {
    #[new]
    fn new(my_call: &str, connect: ConnectTuple, connect_snr_db: f64, auto_accept: bool) -> PyResult<Self> {
        let c = Connect {
            from_call: connect.0,
            to_call: connect.1,
            session_id: connect.2,
            attempt: connect.3,
            max_profile_id: connect.4,
        };
        let inner = ArqReceiver::new(my_call, &c, connect_snr_db, auto_accept, ArqConfig::default()).map_err(verr)?;
        Ok(ArqReceiverPy { inner })
    }

    fn start<'py>(&mut self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.start())
    }

    fn accept<'py>(&mut self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.accept())
    }

    fn decline<'py>(&mut self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.decline())
    }

    fn abort<'py>(&mut self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.abort())
    }

    fn on_tx_done<'py>(&mut self, py: Python<'py>, tx_id: u32) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.on_tx_done(tx_id))
    }

    fn on_timer<'py>(&mut self, py: Python<'py>, name: &str) -> PyResult<Vec<Bound<'py, PyAny>>> {
        actions_py(py, &self.inner.on_timer(name))
    }

    fn on_control<'py>(&mut self, py: Python<'py>, packet: &[u8], snr_db: f64) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let acts = match decode_control(packet) {
            Some(m) => self.inner.on_control(&m, snr_db),
            None => Vec::new(),
        };
        actions_py(py, &acts)
    }

    #[allow(clippy::too_many_arguments)]
    fn on_data_frame<'py>(
        &mut self,
        py: Python<'py>,
        profile_id: u8,
        frame_class: u8,
        payloads: Vec<Option<Vec<u8>>>,
        snr_db: f64,
        freq_offset_hz: f64,
        start_sample: i64,
    ) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let profile = profile_by_id(profile_id).ok_or_else(|| PyValueError::new_err("unknown profile"))?;
        let frame = DecodedFrame {
            profile,
            class: class_of(frame_class)?,
            payloads,
            snr_db,
            freq_offset_hz,
            start_sample,
            cells: Vec::new(),
        };
        actions_py(py, &self.inner.on_data_frame(&frame))
    }

    #[getter]
    fn state(&self) -> String {
        self.inner.state().name().to_string()
    }

    #[getter]
    fn peer(&self) -> String {
        self.inner.peer().to_string()
    }

    #[getter]
    fn pending_tx_id(&self) -> Option<u32> {
        self.inner.pending_tx_id()
    }

    #[getter]
    fn profile_id(&self) -> u8 {
        self.inner.profile().id
    }

    #[getter]
    fn received(&self) -> usize {
        self.inner.received()
    }

    #[getter]
    fn needed(&self) -> usize {
        self.inner.needed()
    }

    #[getter]
    fn transfer_bound_s(&self) -> f64 {
        self.inner.transfer_bound_s()
    }

    #[getter]
    fn failure_reason(&self) -> Option<String> {
        self.inner.failure_reason().map(str::to_owned)
    }

    #[getter]
    fn image<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.inner.image().map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn header(&self) -> Option<HeaderTuple> {
        self.inner.header().map(|h| header_to(&h))
    }
}

#[pymodule]
fn hfcore_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ArqSenderPy>()?;
    m.add_class::<ArqReceiverPy>()?;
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
