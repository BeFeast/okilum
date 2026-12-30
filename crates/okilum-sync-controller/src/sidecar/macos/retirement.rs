//! Durable retirement shared by Connect, Fix and uninstall.
use crate::sidecar::{
    authority::{
        launch::{UninstallStop, VerifiedExit},
        Envelope, StopToken,
    },
    discovery::Discovered,
    store::UnixStore,
};
use anyhow::{ensure, Context, Result};
use std::time::Instant;

pub(super) fn retire(
    store: &UnixStore,
    saved: &Envelope,
    peer: Discovered,
    deadline: Instant,
    stop_live: impl FnOnce(&StopToken) -> Result<VerifiedExit>,
    observe_exit: impl FnOnce(&StopToken) -> Result<()>,
) -> Result<()> {
    ensure!(
        saved.uninstall_stop()? == UninstallStop::Retire,
        "native retirement requires a claimed helper"
    );
    let token = {
        let mut tx = store.begin(deadline)?;
        ensure!(
            tx.current()? == Some(saved),
            "native journal changed during Stop inspection"
        );
        match (saved.stop(), &peer) {
            (Some(operation), _) => StopToken {
                journal_epoch: saved.journal_epoch(),
                operation: operation.clone(),
            },
            (None, Discovered::Live(scope)) => {
                ensure!(
                    saved
                        .launch_registration()
                        .is_some_and(|launch| launch.generation() == scope.generation),
                    "the live Sync helper is not the claimed generation"
                );
                let (next, token) = saved.disable(scope.clone())?;
                tx.commit(next)?;
                token
            }
            _ => anyhow::bail!(
                "existing native Sync helper needs verified recovery; no replacement was started"
            ),
        }
    };

    let proof = if let Discovered::Live(scope) = peer {
        ensure!(
            scope == token.operation.scope,
            "a different Sync helper generation is running"
        );
        stop_live(&token)?
    } else {
        saved.authorize(&token, &token.operation.scope)?;
        // A missing socket or hint proves nothing. Native code checks the
        // previous generation's tree without holding the journal lock.
        observe_exit(&token).context(StopExitUnconfirmed)?;
        let tx = store.begin(deadline)?;
        if let Some(hint) = store.peek_hint().context(StopExitUnconfirmed)? {
            ensure!(
                hint.generation() == token.operation.scope.generation,
                StopExitUnconfirmed
            );
        }
        let proof = VerifiedExit::after_native_stop(saved.binding().clone(), token);
        return commit_retirement(tx, proof, deadline);
    };
    commit_retirement(store.begin(deadline)?, proof, deadline)
}

fn commit_retirement(
    mut tx: crate::sidecar::store::Transaction<crate::sidecar::store::UnixDir>,
    proof: VerifiedExit,
    deadline: Instant,
) -> Result<()> {
    ensure!(Instant::now() < deadline, "native Stop deadline elapsed");
    let retired = tx
        .current()?
        .context("native stop journal missing")?
        .complete_native_retirement(proof)?;
    tx.commit(retired)
}

#[derive(Debug)]
pub struct StopExitUnconfirmed;
impl std::fmt::Display for StopExitUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Okilum could not confirm that the previous Sync helper and its runtime tree exited. Sync Stop is still pending.")
    }
}
impl std::error::Error for StopExitUnconfirmed {}
