//! Station pieces shared by every front end: the busy detector (the channel must be clear before a
//! CONNECT, Ruling R15) and the CW ID (ends each final over, Ruling R14).
pub mod busy;
pub mod cwid;
