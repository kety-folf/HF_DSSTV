//! flrig XML-RPC backend (`http://host:port/RPC2`, 2 s overall timeout per call, no pooled
//! connections so a restarted flrig is reached on the next call).
use std::io::Read;
use std::time::Duration;

use hfstation::ports::{Rig, RigError};
use quick_xml::events::Event;
use quick_xml::Reader;

const TIMEOUT: Duration = Duration::from_secs(2);
/// A reply larger than this is garbage, not flrig.
const MAX_BODY: u64 = 1 << 20;

/// A scalar XML-RPC value (`Other` for structs and arrays, which no call here uses).
#[derive(Debug, Clone, PartialEq)]
pub enum XmlValue {
    Str(String),
    Int(i64),
    Double(f64),
    Bool(bool),
    Nil,
    Other,
}

fn scalar(tag: &str, text: &str) -> Result<XmlValue, String> {
    Ok(match tag {
        "int" | "i4" | "i8" => XmlValue::Int(text.trim().parse().map_err(|_| format!("bad <{tag}> value {text:?}"))?),
        "double" => XmlValue::Double(text.trim().parse().map_err(|_| format!("bad <double> value {text:?}"))?),
        "boolean" => match text.trim() {
            "0" => XmlValue::Bool(false),
            "1" => XmlValue::Bool(true),
            _ => return Err(format!("bad <boolean> value {text:?}")),
        },
        "nil" => XmlValue::Nil,
        "struct" | "array" => XmlValue::Other,
        _ => XmlValue::Str(text.to_string()),
    })
}

/// Parse a `<methodResponse>`: the first `params/param/value`, or an `Err` for a fault or any
/// malformed document. Never panics.
pub fn parse_response(xml: &str) -> Result<XmlValue, String> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<String> = Vec::new();
    let mut in_fault = false;
    let mut fault_text = String::new();
    // stack length while inside the result `value`
    let mut vdepth: Option<usize> = None;
    let mut tag: Option<String> = None;
    let mut text = String::new();
    let mut result: Option<XmlValue> = None;

    // Handles one opening tag (also used for empty tags, followed by `close`).
    fn open(
        name: String,
        stack: &mut Vec<String>,
        in_fault: &mut bool,
        vdepth: &mut Option<usize>,
        tag: &mut Option<String>,
        text: &mut String,
        have_result: bool,
    ) -> Result<(), String> {
        if stack.is_empty() && name != "methodResponse" {
            return Err(format!("unexpected root element <{name}>"));
        }
        stack.push(name.clone());
        if name == "fault" {
            *in_fault = true;
        }
        if vdepth.is_none()
            && !have_result
            && !*in_fault
            && stack.len() == 4
            && stack[1] == "params"
            && stack[2] == "param"
            && stack[3] == "value"
        {
            *vdepth = Some(4);
            *tag = None;
            text.clear();
        } else if let Some(d) = *vdepth {
            if stack.len() == d + 1 {
                *tag = Some(name);
                text.clear(); // whitespace before the typed child is not part of it
            }
        }
        Ok(())
    }
    fn close(
        stack: &mut Vec<String>,
        vdepth: &mut Option<usize>,
        tag: &mut Option<String>,
        text: &mut String,
        result: &mut Option<XmlValue>,
    ) -> Result<(), String> {
        stack.pop();
        if let Some(d) = *vdepth {
            if stack.len() < d {
                let t = tag.take().unwrap_or_default();
                *result = Some(scalar(&t, text)?);
                *vdepth = None;
            }
        }
        Ok(())
    }

    loop {
        match reader.read_event() {
            Err(e) => return Err(format!("bad XML: {e}")),
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                open(name, &mut stack, &mut in_fault, &mut vdepth, &mut tag, &mut text, result.is_some())?;
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                open(name, &mut stack, &mut in_fault, &mut vdepth, &mut tag, &mut text, result.is_some())?;
                close(&mut stack, &mut vdepth, &mut tag, &mut text, &mut result)?;
            }
            Ok(Event::End(_)) => close(&mut stack, &mut vdepth, &mut tag, &mut text, &mut result)?,
            Ok(Event::Text(t)) => {
                let s = t.unescape().map_err(|e| format!("bad XML text: {e}"))?;
                if in_fault {
                    fault_text.push_str(s.trim());
                    fault_text.push(' ');
                } else if let Some(d) = vdepth {
                    if (stack.len() == d && tag.is_none()) || stack.len() == d + 1 {
                        text.push_str(&s);
                    }
                }
            }
            Ok(Event::CData(t)) => {
                if let Some(d) = vdepth {
                    if (stack.len() == d && tag.is_none()) || stack.len() == d + 1 {
                        text.push_str(&String::from_utf8_lossy(&t));
                    }
                }
            }
            Ok(_) => {}
        }
    }
    if stack.first().map(String::as_str) != Some("methodResponse") && !stack.is_empty() {
        return Err("not a methodResponse".to_string());
    }
    if !stack.is_empty() {
        return Err("truncated XML-RPC response".to_string());
    }
    if in_fault {
        return Err(format!("XML-RPC fault: {}", fault_text.trim()));
    }
    result.ok_or_else(|| "no result value in XML-RPC response".to_string())
}

fn request_body(method: &str, param: Option<&str>) -> String {
    let params = match param {
        Some(p) => format!("<params><param><value>{p}</value></param></params>"),
        None => "<params></params>".to_string(),
    };
    format!("<?xml version=\"1.0\"?><methodCall><methodName>{method}</methodName>{params}</methodCall>")
}

pub struct FlrigRig {
    host: String,
    port: u16,
    agent: ureq::Agent,
}

impl FlrigRig {
    pub fn new(host: &str, port: u16) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(TIMEOUT)
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .redirects(0)
            .build();
        FlrigRig { host: host.to_string(), port, agent }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    fn url(&self) -> String {
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("http://[{}]:{}/RPC2", self.host, self.port)
        } else {
            format!("http://{}:{}/RPC2", self.host, self.port)
        }
    }

    fn call(&self, what: &str, method: &str, param: Option<&str>) -> Result<XmlValue, RigError> {
        let failed = |e: String| RigError(format!("flrig {what} failed at {}:{}: {e}", self.host, self.port));
        let resp = self
            .agent
            .post(&self.url())
            .set("Content-Type", "text/xml")
            .send_string(&request_body(method, param))
            .map_err(|e| match e {
                ureq::Error::Status(code, _) => failed(format!("HTTP status {code}")),
                ureq::Error::Transport(t) => RigError(format!(
                    "flrig not reachable at {}:{} — is flrig running? ({what}: {t})",
                    self.host, self.port
                )),
            })?;
        let mut body = Vec::new();
        resp.into_reader().take(MAX_BODY).read_to_end(&mut body).map_err(|e| {
            RigError(format!("flrig not reachable at {}:{} — is flrig running? ({what}: {e})", self.host, self.port))
        })?;
        parse_response(&String::from_utf8_lossy(&body)).map_err(failed)
    }
}

impl Rig for FlrigRig {
    fn name(&self) -> &str {
        "flrig"
    }

    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        let p = if on { "<int>1</int>" } else { "<int>0</int>" };
        self.call("set PTT", "rig.set_ptt", Some(p)).map(|_| ())
    }

    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        let v = self.call("get frequency", "rig.get_vfo", None)?;
        let f = match &v {
            XmlValue::Str(s) => s.trim().parse::<f64>().ok(),
            XmlValue::Int(i) => Some(*i as f64),
            XmlValue::Double(d) => Some(*d),
            _ => None,
        };
        match f {
            Some(f) if f.is_finite() => Ok(Some(f)),
            _ => Err(RigError(format!("flrig returned a bad frequency {v:?}"))),
        }
    }

    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        if !hz.is_finite() {
            return Err(RigError(format!("flrig cannot set frequency {hz}")));
        }
        self.call("set frequency", "rig.set_vfo", Some(&format!("<double>{hz:?}</double>"))).map(|_| ())
    }

    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        match self.call("get mode", "rig.get_mode", None)? {
            XmlValue::Nil => Ok(None),
            XmlValue::Str(s) => Ok(Some(s)),
            XmlValue::Int(i) => Ok(Some(i.to_string())),
            XmlValue::Double(d) => Ok(Some(d.to_string())),
            XmlValue::Bool(b) => Ok(Some(if b { "True" } else { "False" }.to_string())),
            XmlValue::Other => Err(RigError("flrig returned a bad mode (not a scalar)".to_string())),
        }
    }

    fn close(&mut self) {}
}
