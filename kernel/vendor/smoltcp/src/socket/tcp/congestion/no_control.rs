use super::Controller;

/// No congestion window (the socket sends what the peer's window takes)
#[derive(Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct NoControl;

impl Controller for NoControl {}
