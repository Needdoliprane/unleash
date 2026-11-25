//! Moteurs purs du harness : workflow et automatisations, sans I/O ni horloge.
//!
//! - [`workflow`] : rempli par la tranche TR-A (reducer de workflow, F005).
//! - [`automation`] : rempli par la tranche TR-E (données et modes d'automatisation, F019).

pub mod automation;
pub mod workflow;
