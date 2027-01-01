//! The senior notes (`engine_core::notes`): `POST /v1/notes/subscribe` and `POST /v1/notes/redeem`, each signed
//! with the account key and screened, and `GET /v1/notes`, the terms, totals and queue, read from the API's engine
//! copy, which applies only durable batches.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, State};
use axum::{Extension, Json};
use engine_core::command::{Command, NotesRequest};
use engine_core::eip712::{B256, Eip712Domain, notes_redemption_hash, notes_subscription_hash};
use engine_core::event::Event;
use engine_core::notes::{NoteHolding, NoteTerms, WaitingTerms};
use engine_core::request_limits::RequestKind;
use engine_core::types::{AccountId, Millis};
use engine_core::{Engine, Fixed};
use serde::Serialize;

use crate::access::SlotKind;
use crate::api::actions::{SlotFor, api_screen, signature_domain};
use crate::api::{ApiError, ApiResult, ApiState};

/// The most queued redemptions `GET /v1/notes` lists; the queue holds at most one per holder.
const QUEUE_SHOWN: usize = 100;

/// What `GET /v1/notes` returns.
#[derive(Debug, PartialEq, Serialize)]
pub(super) struct NotesView {
    /// The terms in force, absent until the notes are initialised; with none, nothing can be subscribed.
    terms: Option<NoteTerms>,
    /// A change of terms waiting out the cut notice.
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<WaitingTerms>,
    /// Every holding's claim, summed, in USD.
    claims: Fixed,
    /// What a note is worth now, as a share of its claim: 1 while the junior equity is positive.
    value: Fixed,
    /// The claims at that value, in USD.
    notes_value: Fixed,
    /// House NAV, notes included, which the exposure caps read.
    nav: Fixed,
    /// House NAV less the notes' value, which the epoch closes distribute above the liquidity floor.
    junior_nav: Fixed,
    /// The most the claims may be now.
    capacity: Fixed,
    /// What a subscription may add now: the capacity less the claims, at least zero.
    available: Fixed,
    holders: usize,
    /// How many redemptions are queued.
    queued: usize,
    /// The first `QUEUE_SHOWN` queued redemptions, in the order they are paid.
    queue: Vec<RedemptionView>,
}

/// A queued redemption.
#[derive(Debug, PartialEq, Serialize)]
struct RedemptionView {
    ticket: u64,
    account: AccountId,
    /// The claim it takes, in USD, paid at a note's value when it is paid.
    amount: Fixed,
    due: Millis,
    /// Whether it takes the whole claim, the coupon accrued while it waits included.
    whole: bool,
}

/// An account's notes, as the account read shows them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct HoldingView {
    /// What the account is owed at a note's full value, its coupon to `accrued_to` included, in USD.
    claim: Fixed,
    accrued_to: Millis,
    /// What the claim is worth now, in USD.
    value: Fixed,
    /// The part of the claim a queued redemption names, in USD.
    redeeming: Fixed,
}

impl NotesView {
    /// The notes `engine` holds.
    fn of(engine: &Engine) -> Self {
        let notes = engine.notes();
        let claims = notes.map_or(Fixed::ZERO, |notes| notes.claims);
        let capacity = engine.notes_capacity();
        let queue = notes.map_or_else(Vec::new, |notes| {
            notes
                .queue()
                .iter()
                .take(QUEUE_SHOWN)
                .map(|(&ticket, queued)| RedemptionView {
                    ticket,
                    account: queued.account,
                    amount: queued.amount,
                    due: queued.due,
                    whole: queued.whole,
                })
                .collect()
        });
        NotesView {
            terms: notes.map(|notes| notes.terms.clone()),
            waiting: notes.and_then(|notes| notes.waiting.clone()),
            claims,
            value: engine.note_value(),
            notes_value: engine.notes_value(),
            nav: engine.house_nav(),
            junior_nav: engine.junior_nav(),
            capacity,
            available: (capacity - claims).max(Fixed::ZERO),
            holders: notes.map_or(0, |notes| notes.holdings().len()),
            queued: notes.map_or(0, |notes| notes.queue().len()),
            queue,
        }
    }
}

/// `account`'s notes in `engine`, if it holds any.
pub(crate) fn holding(engine: &Engine, account: AccountId) -> Option<HoldingView> {
    let NoteHolding { claim, accrued_to, redeeming } = *engine.notes()?.holdings().get(&account)?;
    Some(HoldingView { claim, accrued_to, value: engine.holding_value(account), redeeming })
}

/// The notes' terms, totals and queue.
/// Error cases:
/// - the sequencer has stopped
pub(super) async fn notes(State(s): State<ApiState>) -> ApiResult<NotesView> {
    Ok(Json(s.read(NotesView::of).await?))
}

/// Moves `amount` of the account's withdrawable cash into its notes, on the account key's signature and a
/// screening that takes a slot outside the reserve, as an order's does.
/// Error cases:
/// - the request is not signed by the account key
/// - the API's screening capacity is full
/// - the sequencer has stopped, or sequencing is halted
pub(super) async fn subscribe(
    State(s): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(req): Json<NotesRequest>,
) -> ApiResult<Vec<Event>> {
    // Only a redemption takes the whole claim; refused before it spends a nonce.
    if req.whole {
        return Err(ApiError::BadRequest("a subscription names its amount, not the whole claim".into()));
    }
    let (request, evidence) = screened(
        &s,
        peer,
        req,
        (RequestKind::SubscribeNotes, notes_subscription_hash),
        SlotFor::Kind(SlotKind::Opening),
    )
    .await?;
    Ok(Json(s.submit_as_trader(Command::AccessSubscribeNotes { request, evidence }).await?))
}

/// Queues a redemption of `amount` of the account's claim, on the account key's signature and a screening that
/// may take the reserve's slot while the account holds notes, as a withdrawal's does.
/// Error cases:
/// - the request is not signed by the account key
/// - the API's screening capacity is full
/// - the sequencer has stopped, or sequencing is halted
pub(super) async fn redeem(
    State(s): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(req): Json<NotesRequest>,
) -> ApiResult<Vec<Event>> {
    let account = req.account;
    let holds = move |engine: &Engine| engine.notes().is_some_and(|notes| notes.holdings().contains_key(&account));
    let (request, evidence) =
        screened(&s, peer, req, (RequestKind::RedeemNotes, notes_redemption_hash), SlotFor::reducing(holds)).await?;
    Ok(Json(s.submit_as_trader(Command::AccessRedeemNotes { request, evidence }).await?))
}

/// The EIP-712 digest of a notes request, given its domain, nonce and expiry.
type NotesHash = fn(&Eip712Domain, &NotesRequest, u64, Millis) -> B256;

/// The request authorised and screened as a withdrawal is: a registered session key's signature passes here, and the
/// engine refuses it in the log, as funds move on the account key alone; a sub-account's request, which its owner
/// signs, is screened as its owner, as the engine checks it.
/// Error cases:
/// - the request is signed by neither the account key nor one of its session keys
/// - the API's screening capacity is full
/// - the sequencer has stopped
async fn screened(
    s: &ApiState,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    mut req: NotesRequest,
    (kind, hash): (RequestKind, NotesHash),
    slot: SlotFor,
) -> Result<(NotesRequest, engine_core::access::AccessEvidence), ApiError> {
    let auth = req.auth.take();
    let admitted = s
        .admit_screened(req.account, auth, (kind, true), |domain, auth| hash(domain, &req, auth.nonce, auth.expires_at))
        .await?;
    req.auth = admitted.auth;
    let auth = req.auth.as_ref().ok_or(ApiError::Unauthorized("missing signature"))?;
    let request_hash = hash(&signature_domain(s), &req, auth.nonce, auth.expires_at);
    let evidence = api_screen(s, peer, admitted.standing, admitted.logged, request_hash, slot).await?;
    Ok((req, evidence))
}
