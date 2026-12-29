//! The watcher's check of every venue quote the trading server logged (`[quotes]`). The watcher opens the trading
//! server's venue connections itself and records each source's books by venue time (`recorder`, `record`); it reads
//! each `Prices` command its copy of the log holds (`tail`) and, once a quote's window has closed, compares the quote
//! with its own record of that source within the window the `PriceVote` contract's rule set in force names, by that rule
//! set's tolerance for the market's asset class (`check`). A quote outside it is checked again on the venue's published
//! history, as `engine vote` reads it, and only a quote that fails both is challenged (`challenge`). A source it does not
//! record is reported unchecked.

mod config;
mod record;
mod recorder;

pub use self::config::{QuoteChallenger, QuotesSection};
pub(crate) use self::record::{Record, Seen, SeriesKey};
pub(crate) use self::recorder::Recorder;
