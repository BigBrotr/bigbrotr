//! The share of a reader (docs/spec/api.md#budget, docs/spec/api.md#access): the rows of a minute that a token or a site
//! (`Client::site`) may read, the requests of a site at once, and the queue of each class of readers. All numbers are
//! start values. No two readers share a quota of rows: whoever used it up would shut the others out.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use bigbrotr_core::doc::Quota;
use bigbrotr_query::{Budget, RowCount, in_a_slot};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, SemaphorePermit};
use tokio::time::Instant;

use super::problem::Problem;
use crate::access::Holder;

/// The windows of one serve at one time, so that a flood of sites takes a bounded memory. Beyond them a site has none: it
/// reads with no quota of rows, and its logins count with those of the others beyond.
const MAX_WINDOWS: usize = 65_536;
/// How often a full table looks for windows that ended: a look reads all of them.
const SWEEP: Duration = Duration::from_secs(1);
/// A site with its requests at once all open: one of them ends in this time as a rule.
const OPEN_RETRY_S: u32 = 1;

/// The limits of one serve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The time of a quota: a minute.
    pub window: Duration,
    /// The rows of one site in it.
    pub site_rows: u64,
    /// The requests at once of one site.
    pub site_open: usize,
    /// The tries of one site at `/login`.
    pub logins: u64,
    /// The requests with a token that read at once, as many as the places of serve on the login `reader`
    /// (docs/spec/deploy.md#places); the others wait.
    pub operator_slots: usize,
    /// The anonymous ones, as many as the login `reader_public` takes.
    pub anonymous_slots: usize,
    /// The requests of one class that wait.
    pub waiting: usize,
    /// The most that one request with a token reads (docs/spec/api.md#budget).
    pub operator_budget: Budget,
    /// The most that an anonymous one reads.
    pub anonymous_budget: Budget,
}

impl Limits {
    pub const START: Limits = Limits {
        window: Duration::from_secs(60),
        site_rows: 200_000_000,
        site_open: 4,
        logins: 10,
        operator_slots: 16,
        anonymous_slots: 8,
        waiting: 64,
        operator_budget: Budget::OPERATOR,
        anonymous_budget: Budget::ANONYMOUS,
    };
}

/// Whose window it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Payer {
    /// By the name of the token.
    Token(String),
    Site(IpAddr),
    /// Every site beyond `MAX_WINDOWS`, for its logins alone.
    OtherSites,
}

/// The window of one payer: `Limits::window` from its first request.
struct Window {
    ends: Instant,
    rows: u64,
    logins: u64,
}

impl Window {
    fn new(ends: Instant) -> Window {
        Window {
            ends,
            rows: 0,
            logins: 0,
        }
    }

    /// The whole seconds until it ends, at least 1.
    fn left_s(&self, now: Instant) -> u32 {
        let left = self.ends.saturating_duration_since(now);
        let whole = left.as_millis().div_ceil(1_000).max(1);
        u32::try_from(whole).unwrap_or(u32::MAX)
    }
}

/// A quota as the RateLimit headers tell it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Standing {
    /// What it counts: `rows` or `logins`.
    pub(super) unit: &'static str,
    pub(super) limit: u64,
    /// `None` when another limit refused the request: the rows that are left would tell a reader without a token how many
    /// the last read took, with those of the events that are hidden from it.
    pub(super) left: Option<u64>,
    pub(super) reset_s: u32,
    pub(super) window_s: u64,
}

impl Standing {
    /// The RateLimit headers of the IETF draft.
    pub(super) fn tell(&self, headers: &mut HeaderMap) {
        let Standing {
            unit,
            limit,
            left,
            reset_s,
            window_s,
        } = self;
        let policy = format!("\"{unit}\";q={limit};w={window_s}");
        let now = left.map(|left| format!("\"{unit}\";r={left};t={reset_s}"));
        for (name, value) in [("ratelimit-policy", Some(policy)), ("ratelimit", now)] {
            if let Some(Ok(value)) = value.map(|value| HeaderValue::from_str(&value)) {
                headers.insert(HeaderName::from_static(name), value);
            }
        }
    }
}

/// The windows of every payer.
struct Windows {
    /// Of one window.
    length: Duration,
    of: HashMap<Payer, Window>,
    swept: Option<Instant>,
}

impl Windows {
    /// The window of `payer` at `now`, a new one when the last has ended.
    fn at(&mut self, payer: &Payer, now: Instant) -> &mut Window {
        let ends = now + self.length;
        let window = self.of.entry(payer.clone());
        let window = window.or_insert_with(|| Window::new(ends));
        if window.ends <= now {
            (window.ends, window.rows, window.logins) = (ends, 0, 0);
        }
        window
    }

    /// `site` as a payer, while it has a window or the table has a place for one.
    fn site(&mut self, site: IpAddr, now: Instant) -> Option<Payer> {
        let payer = Payer::Site(site);
        if self.of.len() < MAX_WINDOWS || self.of.contains_key(&payer) {
            return Some(payer);
        }
        if self.swept.is_none_or(|at| now.duration_since(at) >= SWEEP) {
            self.swept = Some(now);
            self.of.retain(|_, w| w.ends > now);
        }
        (self.of.len() < MAX_WINDOWS).then_some(payer)
    }
}

/// A queue: the requests that read, and those that wait for one of them to end.
struct Queue {
    places: Arc<Semaphore>,
    slots: Arc<Semaphore>,
    /// Half of the slots.
    half: usize,
    /// Wakes the requests that wait for a turn of their site, at the end of each turn.
    ended: Notify,
}

impl Queue {
    fn new(slots: usize, waiting: usize) -> Queue {
        Queue {
            places: Arc::new(Semaphore::new(slots + waiting)),
            slots: Arc::new(Semaphore::new(slots)),
            half: slots.div_ceil(2),
            ended: Notify::new(),
        }
    }

    /// A slot, after the requests that came before; `None` when the queue is full.
    async fn enter(&self) -> Option<Slot> {
        let place = Arc::clone(&self.places).try_acquire_owned().ok()?;
        let slot = Arc::clone(&self.slots).acquire_owned().await.ok()?;
        Some(Slot {
            _place: place,
            _slot: slot,
            _turn: None,
        })
    }

    /// A second slot for a request that has one, when half of the slots stay free after it; it waits for none. So no more
    /// than a quarter of the slots are second ones.
    fn second(&self) -> Option<SemaphorePermit<'_>> {
        // looked at after it is taken: two requests at one instant see the slot of each other
        let second = self.slots.try_acquire().ok()?;
        (self.slots.available_permits() >= self.half).then_some(second)
    }
}

struct Slot {
    _place: OwnedSemaphorePermit,
    _slot: OwnedSemaphorePermit,
    /// Of an anonymous request. After the slot, which is free when the turn ends.
    _turn: Option<Turn>,
}

/// The anonymous requests of one site, from the first one that comes to the last one that goes.
struct Site {
    /// The requests at once (`Open`).
    open: usize,
    /// Those of them that have a slot or wait for one in the queue.
    turns: usize,
    /// The others stand in it, in the order in which they came: the first one alone waits for its turn.
    line: Arc<Semaphore>,
}

impl Site {
    fn new() -> Site {
        Site {
            open: 0,
            turns: 0,
            line: Arc::new(Semaphore::new(1)),
        }
    }
}

/// The turn of one request of a site, from its place in the queue on (`Shares::turn`).
struct Turn {
    shares: Arc<Shares>,
    site: IpAddr,
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(of) = self.shares.sites().get_mut(&self.site) {
            of.turns -= 1;
        }
        self.shares.anonymous.ended.notify_waiters();
    }
}

/// Whether a request holds its second slot now.
#[derive(Default)]
pub(super) struct SecondSlot(AtomicBool);

impl SecondSlot {
    /// `None` while it is held. It is free again when the guard drops, also with a request that goes away.
    fn take(&self) -> Option<HeldSecond<'_>> {
        let was_held = self.0.swap(true, Ordering::AcqRel);
        (!was_held).then_some(HeldSecond(&self.0))
    }
}

struct HeldSecond<'a>(&'a AtomicBool);

impl Drop for HeldSecond<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// What all requests of one serve share.
pub(super) struct Shares {
    limits: Limits,
    windows: Mutex<Windows>,
    sites: Mutex<HashMap<IpAddr, Site>>,
    operator: Queue,
    anonymous: Queue,
}

impl Shares {
    pub(super) fn new(limits: Limits) -> Shares {
        Shares {
            limits,
            windows: Mutex::new(Windows {
                length: limits.window,
                of: HashMap::new(),
                swept: None,
            }),
            sites: Mutex::default(),
            operator: Queue::new(limits.operator_slots, limits.waiting),
            anonymous: Queue::new(limits.anonymous_slots, limits.waiting),
        }
    }

    pub(super) fn limits(&self) -> Limits {
        self.limits
    }

    /// The rows of a minute of one site, and its requests at once.
    pub(super) fn of_site(&self) -> (u64, usize) {
        (self.limits.site_rows, self.limits.site_open)
    }

    /// The most that one request reads.
    pub(super) fn budget(&self, has_token: bool) -> Budget {
        if has_token {
            self.limits.operator_budget
        } else {
            self.limits.anonymous_budget
        }
    }

    fn windows(&self) -> MutexGuard<'_, Windows> {
        self.windows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sites(&self) -> MutexGuard<'_, HashMap<IpAddr, Site>> {
        self.sites.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets a request of `holder`, or an anonymous one of `site`, read: `429` with the quota that is used, or `503`
    /// with a full queue. The rows of `rows` go to its payer when the pass goes.
    pub(super) async fn enter(
        self: &Arc<Self>,
        holder: Option<&Holder>,
        site: IpAddr,
        rows: RowCount,
    ) -> Result<Pass, Problem> {
        // From here the pass counts, also while it waits: a client that goes away gives its place back.
        let mut pass = self.open(holder, site, rows)?;
        let (queue, turn) = match holder {
            None => (&self.anonymous, Some(self.turn(site).await)),
            Some(_) => (&self.operator, None),
        };
        let slot = queue.enter().await.ok_or_else(Problem::busy)?;
        pass.slot = Some(Slot {
            _turn: turn,
            ..slot
        });
        Ok(pass)
    }

    /// Waits until `site` may take one more slot: while it has none, or no more with it than stay free. So one site alone
    /// gets half of the slots, a new one finds a slot as a rule, and the queue holds one request of each at most: the first
    /// read of a site never waits behind several of another. Its own requests go in the order in which they came: `ended`
    /// wakes all who wait, in no order.
    async fn turn(self: &Arc<Self>, site: IpAddr) -> Turn {
        let line = Arc::clone(&self.sites().entry(site).or_insert_with(Site::new).line);
        let _first = line.acquire().await;
        loop {
            let ended = self.anonymous.ended.notified();
            if self.begins_turn(site) {
                return Turn {
                    shares: Arc::clone(self),
                    site,
                };
            }
            ended.await;
        }
    }

    fn begins_turn(&self, site: IpAddr) -> bool {
        let free = self.anonymous.slots.available_permits();
        self.sites().get_mut(&site).is_some_and(|of| {
            let begins = of.turns == 0 || of.turns + 1 < free;
            of.turns += usize::from(begins);
            begins
        })
    }

    /// The results of two reads of one request, which has a slot: side by side when the queue of its class gives a second
    /// one now (`Queue::second`), else one after the other. `second_slot`: whether the request has its second slot, so a read
    /// that is itself two takes no third one. So a request never has more than two reads at once, and the reads of all
    /// requests are never more than the slots of their ClickHouse user.
    pub(super) async fn both<A, B>(
        &self,
        has_token: bool,
        second_slot: &SecondSlot,
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
    ) -> (A, B) {
        let queue = if has_token {
            &self.operator
        } else {
            &self.anonymous
        };
        let held = second_slot.take();
        match held.as_ref().and_then(|_| queue.second()) {
            Some(_second) => tokio::join!(first, in_a_slot(second)),
            None => {
                // it is free for what these reads ask
                drop(held);
                (first.await, second.await)
            }
        }
    }

    /// The same for a request that reads no table: it is one of the requests at once of its site, and it waits for no
    /// slot.
    pub(super) fn open(
        self: &Arc<Self>,
        holder: Option<&Holder>,
        site: IpAddr,
        rows: RowCount,
    ) -> Result<Pass, Problem> {
        let payer = self.pay(holder, site, Instant::now())?;
        let open = match holder {
            None => Some(self.one_more(site)?),
            Some(_) => None,
        };
        Ok(Pass {
            shares: Arc::clone(self),
            payer,
            rows,
            slot: None,
            open,
        })
    }

    /// One more of the requests at once of `site`.
    fn one_more(self: &Arc<Self>, site: IpAddr) -> Result<Open, Problem> {
        let mut sites = self.sites();
        if sites.get(&site).map_or(0, |of| of.open) >= self.limits.site_open {
            let standing = Standing {
                unit: "rows",
                limit: self.limits.site_rows,
                left: None,
                reset_s: OPEN_RETRY_S,
                window_s: self.limits.window.as_secs(),
            };
            return Err(Problem::rate_limited(
                Quota::Site,
                OPEN_RETRY_S,
                Some(standing),
            ));
        }
        sites.entry(site).or_insert_with(Site::new).open += 1;
        Ok(Open {
            shares: Arc::clone(self),
            site,
        })
    }

    /// The payer of a request at `now`, whose quota is not used; `None`: nobody counts it.
    fn pay(
        &self,
        holder: Option<&Holder>,
        site: IpAddr,
        now: Instant,
    ) -> Result<Option<Payer>, Problem> {
        let mut windows = self.windows();
        let (payer, limit, quota) = match holder {
            None => (
                windows.site(site, now),
                Some(self.limits.site_rows),
                Quota::Site,
            ),
            Some(holder) => (
                Some(Payer::Token(holder.name.clone())),
                holder.rows_per_minute,
                Quota::Token,
            ),
        };
        let Some((payer, limit)) = payer.zip(limit) else {
            return Ok(None);
        };
        self.check(windows.at(&payer, now), limit, quota, now)?;
        Ok(Some(payer))
    }

    /// The quota of a token, for the headers of an answer to it; `None` for one that has none.
    pub(super) fn of_token(&self, holder: &Holder) -> Option<Standing> {
        let now = Instant::now();
        let payer = Payer::Token(holder.name.clone());
        let limit = holder.rows_per_minute?;
        Some(self.standing(self.windows().at(&payer, now), limit, now))
    }

    /// One more try at the login from `site`.
    pub(super) fn log_in(&self, site: IpAddr) -> Result<(), Problem> {
        let now = Instant::now();
        let mut windows = self.windows();
        let payer = windows.site(site, now).unwrap_or(Payer::OtherSites);
        let window = windows.at(&payer, now);
        if window.logins >= self.limits.logins {
            let standing = Standing {
                unit: "logins",
                limit: self.limits.logins,
                left: Some(0),
                reset_s: window.left_s(now),
                window_s: self.limits.window.as_secs(),
            };
            return Err(Problem::rate_limited(
                Quota::Site,
                standing.reset_s,
                Some(standing),
            ));
        }
        window.logins += 1;
        Ok(())
    }

    /// `429` when the rows of `window` reached `limit`. The request that passes the limit is answered: its rows are
    /// known only after it.
    fn check(
        &self,
        window: &Window,
        limit: u64,
        quota: Quota,
        now: Instant,
    ) -> Result<(), Problem> {
        if window.rows < limit {
            return Ok(());
        }
        let standing = self.standing(window, limit, now);
        Err(Problem::rate_limited(
            quota,
            standing.reset_s,
            Some(standing),
        ))
    }

    fn standing(&self, window: &Window, limit: u64, now: Instant) -> Standing {
        Standing {
            unit: "rows",
            limit,
            left: Some(limit.saturating_sub(window.rows)),
            reset_s: window.left_s(now),
            window_s: self.limits.window.as_secs(),
        }
    }

    /// Adds `rows` to the window of `payer`, whose request ended at `now`.
    fn settle(&self, payer: &Payer, rows: u64, now: Instant) {
        let mut windows = self.windows();
        let window = windows.at(payer, now);
        window.rows = window.rows.saturating_add(rows);
    }
}

/// One of the requests at once of a site, until its client has the whole answer or is gone: serve holds an answer
/// that nobody reads in its memory.
pub(crate) struct Open {
    shares: Arc<Shares>,
    site: IpAddr,
}

impl Drop for Open {
    fn drop(&mut self) {
        if let Entry::Occupied(mut of) = self.shares.sites().entry(self.site) {
            of.get_mut().open -= 1;
            if of.get().open == 0 {
                of.remove();
            }
        }
    }
}

/// The right of one request to read. Its end settles the rows, also when the client went away in the middle.
pub(super) struct Pass {
    shares: Arc<Shares>,
    payer: Option<Payer>,
    rows: RowCount,
    slot: Option<Slot>,
    /// `None` for a token. After the slot, whose turn is one of the site.
    open: Option<Open>,
}

impl Pass {
    /// Ends the reads. What is left is the answer.
    pub(super) fn end(mut self) -> Option<Open> {
        self.open.take()
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        if let Some(payer) = &self.payer {
            self.shares.settle(payer, self.rows.rows(), Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use crate::http::client::Trust;

    use super::*;

    const LIMITS: Limits = Limits {
        site_rows: 100,
        logins: 2,
        ..Limits::START
    };

    fn site(n: u32) -> IpAddr {
        Ipv4Addr::from(n).into()
    }

    /// The site of the address `host` in the /64 number `network` of the /48 number `of`.
    fn of_network(of: u16, network: u16, host: u16) -> IpAddr {
        let address = Ipv6Addr::new(0x2001, 0xdb8, of, network, 0, 0, 0, host);
        let client = Trust::default().client(address.into(), &HeaderMap::new());
        client.site
    }

    fn quota<T>(refused: &Result<T, Problem>) -> Option<Quota> {
        refused.as_ref().err().and_then(|p| p.doc("").quota)
    }

    /// The payer of a request that has one.
    fn pay(shares: &Shares, site: IpAddr, now: Instant) -> Payer {
        shares.pay(None, site, now).unwrap().unwrap()
    }

    // Property: two reads of one request stand side by side only while half of the slots stay free after the second one:
    // with two of four slots taken by requests the second read starts after the first has ended. A request that ends gives
    // back both slots. Source of truth: four slots, and reads that say when they start.
    #[tokio::test]
    async fn two_reads_take_two_slots() {
        let shares = Arc::new(Shares::new(Limits {
            anonymous_slots: 4,
            ..LIMITS
        }));
        let enter = |n| shares.enter(None, site(n), RowCount::new(1));
        let order = |met: Arc<Semaphore>, waits: bool| {
            let shares = Arc::clone(&shares);
            async move {
                let said = Mutex::new(Vec::new());
                let say = |word| said.lock().unwrap().push(word);
                let first = async {
                    say("first starts");
                    if waits {
                        // ends only beside a second read that runs
                        met.acquire().await.unwrap().forget();
                    }
                    say("first ends");
                };
                let second = async {
                    say("second starts");
                    met.add_permits(1);
                    shares.anonymous.slots.available_permits()
                };
                let ((), left) = shares
                    .both(false, &SecondSlot::default(), first, second)
                    .await;
                (said.into_inner().unwrap(), left)
            }
        };
        let one = enter(1).await.unwrap();
        let (said, left) = order(Arc::new(Semaphore::new(0)), true).await;
        assert_eq!(said, ["first starts", "second starts", "first ends"]);
        assert_eq!(left, 2);
        assert_eq!(shares.anonymous.slots.available_permits(), 3);

        let two = enter(2).await.unwrap();
        let (said, left) = order(Arc::new(Semaphore::new(0)), false).await;
        assert_eq!(said, ["first starts", "first ends", "second starts"]);
        assert_eq!(left, 2);
        // the slots of the operator are others
        let ((), ()) = shares
            .both(true, &SecondSlot::default(), async {}, async {})
            .await;
        drop((one, two));
        assert_eq!(shares.anonymous.slots.available_permits(), 4);
    }

    // Property: a request has two slots at most, also when one of its two reads is itself two; when they end or go away, its
    // next two reads stand side by side again. Source of truth: the free ones of 8 slots.
    #[tokio::test]
    async fn a_read_of_two_takes_no_third_slot() {
        let shares = Arc::new(Shares::new(Limits::START));
        let free = || shares.anonymous.slots.available_permits();
        let _pass = shares.enter(None, site(1), RowCount::new(1)).await;
        let slot = SecondSlot::default();
        let count = async || free();
        for _ in 0..2 {
            let two = shares.both(false, &slot, count(), count());
            let (inner, outer) = shares.both(false, &slot, two, count()).await;
            assert_eq!((inner, outer), ((6, 6), 6));
            assert_eq!(free(), 7);
            // the same with the two as the second read, by a reader who goes away
            let endless = || std::future::pending::<()>();
            let two = shares.both(false, &slot, endless(), endless());
            let mut reads = Box::pin(shares.both(false, &slot, endless(), two));
            tokio::select! {
                biased;
                _ = &mut reads => unreachable!("a read with no end"),
                () = std::future::ready(()) => assert_eq!(free(), 6),
            }
        }
        assert_eq!(free(), 7);
    }

    // Property: at every number of slots a site whose requests never end, each with two reads, leaves a slot to the first
    // request of another one; when they go away, all slots are free. Source of truth: the numbers of slots of
    // docs/spec/deploy.md#places, 2 to 8, and the 4 requests at once of docs/spec/api.md#access.
    #[tokio::test(start_paused = true)]
    async fn one_site_leaves_slots() {
        for (slots, held) in [(2, 1), (3, 1), (4, 2), (6, 3), (8, 5)] {
            let shares = Arc::new(Shares::new(Limits {
                anonymous_slots: slots,
                ..Limits::START
            }));
            let free = || shares.anonymous.slots.available_permits();
            let endless = || {
                let shares = Arc::clone(&shares);
                tokio::spawn(async move {
                    let _pass = shares.enter(None, site(1), RowCount::new(1)).await;
                    let second = SecondSlot::default();
                    let read = std::future::pending::<()>;
                    shares.both(false, &second, read(), read()).await
                })
            };
            let open: Vec<_> = (0..4).map(|_| endless()).collect();
            // the clock goes on when nothing else can
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(free(), slots - held, "{slots} slots");
            let other = shares.enter(None, site(2), RowCount::new(1));
            let other = tokio::time::timeout(Duration::ZERO, other).await;
            assert!(other.unwrap().is_ok(), "{slots} slots");
            for request in open {
                request.abort();
                assert!(request.await.is_err());
            }
            assert_eq!(free(), slots);
        }
    }

    // Property: on the smallest machine two sites that read without end, each with all its requests at once, let every
    // request of a third one through after one of their reads at most. Source of truth: 2 slots
    // (docs/spec/deploy.md#places), and reads of 5 s on a clock that stands still while anything runs.
    #[tokio::test(start_paused = true)]
    async fn sites_take_turns() {
        const READ: Duration = Duration::from_secs(5);
        let shares = Arc::new(Shares::new(Limits {
            anonymous_slots: 2,
            ..Limits::START
        }));
        let mut greedy = tokio::task::JoinSet::new();
        for of in [1, 1, 1, 1, 2, 2, 2, 2] {
            let shares = Arc::clone(&shares);
            greedy.spawn(async move {
                loop {
                    let pass = shares.enter(None, site(of), RowCount::new(1)).await;
                    tokio::time::sleep(READ).await;
                    drop(pass);
                }
            });
        }
        for _ in 0..20 {
            // at another moment of their reads each time
            tokio::time::sleep(Duration::from_millis(3_700)).await;
            let asked = Instant::now();
            let pass = shares.enter(None, site(3), RowCount::new(1)).await;
            assert!(pass.is_ok());
            assert!(asked.elapsed() <= READ, "{:?}", asked.elapsed());
        }
        assert!(greedy.try_join_next().is_none());
    }

    // Property: the requests of one site get their slots in the order in which they came, also when the next one comes at
    // the moment at which a slot is free, and one whose client goes away holds nobody up. Source of truth: the order
    // written here.
    #[tokio::test]
    async fn a_site_goes_in_order() {
        let shares = Arc::new(Shares::new(Limits {
            anonymous_slots: 2,
            ..Limits::START
        }));
        let first = shares.enter(None, site(1), RowCount::new(1)).await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut waiting = Vec::new();
        for n in 1..=3 {
            let (shares, order) = (Arc::clone(&shares), Arc::clone(&order));
            waiting.push(tokio::spawn(async move {
                let _pass = shares.enter(None, site(1), RowCount::new(1)).await;
                order.lock().unwrap().push(n);
            }));
            tokio::task::yield_now().await;
        }
        waiting.swap_remove(0).abort();
        tokio::task::yield_now().await;
        drop(first);
        let last = shares.enter(None, site(1), RowCount::new(1)).await;
        assert!(last.is_ok());
        assert_eq!(*order.lock().unwrap(), [2, 3]);
    }

    // Property: the networks of one /48 take turns as one, those of another /48 have a turn of their own, and so has each
    // address of IPv4. Source of truth: 2 slots, of which one site alone gets one.
    #[tokio::test]
    async fn a_site_takes_turns_as_one() {
        for (first, next, is_one) in [
            (of_network(1, 1, 1), of_network(1, 2, 1), true),
            (of_network(1, 0, 1), of_network(1, 0xffff, 1), true),
            (of_network(1, 1, 1), of_network(2, 1, 1), false),
            (site(1), site(2), false),
            (site(1), site(1), true),
        ] {
            let shares = Arc::new(Shares::new(Limits {
                anonymous_slots: 2,
                ..Limits::START
            }));
            let reads = shares.enter(None, first, RowCount::new(1)).await;
            let waits = shares.enter(None, next, RowCount::new(1));
            let waits = tokio::time::timeout(Duration::ZERO, waits).await;
            assert_eq!(waits.is_err(), is_one, "{first} {next}");
            drop((reads, waits));
            assert!(shares.sites().is_empty(), "{first} {next}");
        }
    }

    // Property: a site has 4 requests at once and no more, those that read, those that wait and those whose answer nobody has
    // taken yet, whatever number of networks they come from: the next one gets `429`, and each that ends gives its place
    // back. Source of truth: docs/spec/api.md#access.
    #[tokio::test]
    async fn the_requests_at_once_of_a_site() {
        let shares = Arc::new(Shares::new(Limits {
            anonymous_slots: 2,
            ..Limits::START
        }));
        let ask = |n| shares.enter(None, of_network(1, n, 1), RowCount::new(1));
        let unread = ask(1).await.unwrap().end();
        let reads = ask(2).await;
        let mut waits = [3, 4].map(|n| Box::pin(ask(n)));
        for request in &mut waits {
            assert!(futures_util::poll!(request).is_pending());
        }
        assert_eq!(quota(&ask(5).await), Some(Quota::Site));
        let [first, _second] = waits;
        drop(first);
        let mut next = Box::pin(ask(5));
        assert!(futures_util::poll!(&mut next).is_pending());
        assert_eq!(quota(&ask(6).await), Some(Quota::Site));
        drop(unread);
        assert!(futures_util::poll!(Box::pin(ask(6))).is_pending());
        drop((reads, _second, next));
        assert!(shares.sites().is_empty());
    }

    // Property: rows count for one minute from the first request of their payer, and no longer; the rows of one site touch no
    // other one. Source of truth: docs/spec/api.md#access (rows a minute), with the limits above.
    #[test]
    fn a_quota_ends_with_its_minute() {
        let shares = Shares::new(LIMITS);
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let (a, b, c) = (site(1), site(2), site(3));

        shares.settle(&pay(&shares, a, at(0)), 99, at(1));
        shares.settle(&pay(&shares, a, at(2)), 1, at(3));
        assert_eq!(quota(&shares.pay(None, a, at(59))), Some(Quota::Site));

        shares.settle(&pay(&shares, b, at(10)), 200, at(11));
        assert!(shares.pay(None, c, at(59)).is_ok());
        // The minute of the first site ends; that of the second began 10 s later.
        assert!(shares.pay(None, a, at(60)).is_ok());
        assert_eq!(quota(&shares.pay(None, b, at(69))), Some(Quota::Site));
        assert!(shares.pay(None, b, at(70)).is_ok());
    }

    // Property: a site is one entry of the table, whatever number of addresses it asks from: after 70,000 addresses of one
    // /48 that took all they get, a new visitor reads and has all its tries at the login. Source of truth: the 65,536
    // windows (docs/spec/api.md#access), which so many addresses would fill, and the 2 tries of the limits above.
    #[test]
    fn a_site_of_many_addresses_is_one() {
        let shares = Shares::new(LIMITS);
        let now = Instant::now();
        for n in 0..70_000u32 {
            let [_, host, high, low] = n.to_be_bytes();
            let from = of_network(1, u16::from_be_bytes([high, low]), host.into());
            if let Ok(Some(payer)) = shares.pay(None, from, now) {
                shares.settle(&payer, 100, now);
            }
            let _ = shares.log_in(from);
        }
        assert_eq!(shares.windows().of.len(), 1);
        let new = of_network(2, 1, 1);
        assert_eq!(pay(&shares, new, now), Payer::Site(new));
        let tries: Vec<bool> = (0..3).map(|_| shares.log_in(new).is_ok()).collect();
        assert_eq!(tries, [true, true, false]);
    }

    // Property: a flood of sites takes a bounded table and shuts no reader out: past its size one more reads without a
    // quota, while those beyond share the tries at the login; a site that has a window keeps it, and the places of ended
    // windows are given again. Source of truth: `MAX_WINDOWS` and the limits above.
    #[test]
    fn a_flood_of_sites_shuts_no_reader_out() {
        let shares = Shares::new(LIMITS);
        let start = Instant::now();
        let many = u32::try_from(MAX_WINDOWS).unwrap();
        for n in 0..many {
            shares.settle(&pay(&shares, site(n), start), 100, start);
        }
        let (late, later) = (site(many), site(many + 1));
        let tries = [late, late, late, later].map(|site| shares.log_in(site).is_ok());
        assert_eq!(tries, [true, true, false, false]);
        for _ in 0..200 {
            let paid = shares.pay(None, late, start);
            assert!(matches!(paid, Ok(None)), "{:?}", quota(&paid));
        }
        assert!(shares.windows().of.len() <= MAX_WINDOWS + 1);
        assert_eq!(quota(&shares.pay(None, site(7), start)), Some(Quota::Site));

        let next = start + LIMITS.window + SWEEP;
        assert_eq!(pay(&shares, late, next), Payer::Site(late));
        assert_eq!(shares.windows().of.len(), 1);
    }
}
