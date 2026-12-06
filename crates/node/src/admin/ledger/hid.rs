//! The Ledger on USB HID, through `coins-ledger`'s transport, which this crate builds only with its `ledger`
//! feature: `engine admin` on the operator's computer, never the enclave's image.

use std::time::Duration;

use anyhow::Context;
use coins_ledger::{ApduCommand, Ledger as Device};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::admin::ledger::{Answer, Exchange, Transport};

/// How long the device may take to answer one APDU: a signature waits for the operator to read both hashes on the
/// device and confirm them.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

/// The first Ledger on USB.
pub(crate) struct Hid(Mutex<Device>);

impl Hid {
    /// The first Ledger connected over USB.
    /// Error cases:
    /// - none is connected, or the operating system refuses access to it
    pub(crate) async fn connect() -> anyhow::Result<Self> {
        let device = tokio::task::spawn_blocking(Device::open_first_hid)
            .await
            .context("opening the Ledger")?
            .context("no Ledger is connected over USB, or it cannot be opened")?;
        Ok(Self(Mutex::new(device)))
    }
}

impl Transport for Hid {
    /// Sends `apdu`, `[cla, ins, p1, p2, lc, data..]`, and waits for the device's answer.
    fn exchange<'a>(&'a self, apdu: Vec<u8>) -> Exchange<'a> {
        Box::pin(async move {
            let [cla, ins, p1, p2, _, ref data @ ..] = apdu[..] else {
                anyhow::bail!("an APDU has a five-byte header");
            };
            let command = ApduCommand::builder().cla(cla).ins(ins).p1(p1).p2(p2).data(data).build()?;
            let mut device = self.0.lock().await;
            let answer = timeout(ANSWER_TIMEOUT, device.exchange(command))
                .await
                .with_context(|| format!("the Ledger did not answer within {ANSWER_TIMEOUT:?}"))?
                .context("exchanging with the Ledger")?;
            Ok(Answer { data: answer.data().to_vec(), status: answer.status().raw() })
        })
    }
}
