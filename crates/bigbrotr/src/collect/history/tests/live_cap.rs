//! Which relays are live under `transfer_per_month`, through the role (docs/spec/flow.md#live-cap; the choice is in
//! `config::live_cap`, its times in `collect::live_cap`).

use bigbrotr_replay::fixtures::synthetic_at;

use super::asks::write_class;
use super::*;
use crate::config::live_cap::LiveTraffic;

const DAY_S: u64 = 86_400;
/// What each relay is said to send live in a day. Out of live it takes a tenth.
const DAY: u64 = 1_000;
/// 27 days are left at `START_S`: 2,701 bytes a day, 90% of which hold two live relays and the revisits of two.
const CAP: u64 = 73_000;

/// The governor row of a collect that received `used` bytes in December.
async fn counted(db: &TempDb, used: u64) {
    let transfer = serde_json::json!({ "transfer": {
        "day": START_S / DAY_S, "used": used, "live_today": 0, "history_today": 0, "live_last_day": 0,
    }});
    db.postgres()
        .execute(
            "INSERT INTO governor VALUES (1, now(), 0, 0, 'reading', 'pause', 'none', 0, 0, 0, 0, 0, 0, 0, '', $1::text::jsonb) \
             ON CONFLICT (id) DO UPDATE SET stages = EXCLUDED.stages",
            &[&transfer.to_string()],
        )
        .await
        .unwrap();
}

// live_cap::the_month_stays_under_the_cap. Property: of four relays whose live traffic is above the cap the last two lines
// of the seed list leave live, whose rows say `traffic_limit`; an event that such a relay alone gets is in the record
// after its revisit. The live places of the relays that leave are free for history. When the month has used the cap no relay
// is live; the next month brings back what it holds; and with cap 0 every relay is live. Source of truth: the numbers above by hand, the live subscriptions that the replay
// relays count, `sightings` and `relay_status` by SQL. Restricted: a cap that is used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_month_stays_under_the_cap() {
    let db = TempDb::new().await;
    let class = ReplayClass::Nip77(Nip77::default());
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(20, START_S - 60),
        relays: 4,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![class; 4],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        write_class(&db, *relay, Class::Nip77).await;
    }
    let asked = Arc::new(Mutex::new((0, 0)));
    let follow = |asked: &Arc<Mutex<(u64, u64)>>| -> Follow {
        let sockets = Sockets {
            live: 4,
            history: 20,
        };
        let (asked, follow) = (Arc::clone(asked), sockets.follow());
        Box::new(move |relays| {
            *asked.lock().unwrap() = (relays.live, relays.history);
            follow(relays)
        })
    };
    let wiring = |cap, first_step| Wiring {
        plan_net: true,
        runner_starts: true,
        discovered: true,
        follow: follow(&asked),
        seeds: relays.iter().map(|(_, url)| url.clone()).collect(),
        traffic: LiveTraffic::same(cap, DAY),
        first_step,
        ..Wiring::default()
    };
    let live = || [0, 1, 2, 3].map(|i| net.live_subscriptions(i));
    counted(&db, 0).await;
    let since = START_S - 3_600;
    let mut role = Role::start_with(&db, &relays, since, wiring(CAP, 0)).await;
    role.until("two live relays", || async { live() == [1, 1, 0, 0] })
        .await;
    assert_eq!(*asked.lock().unwrap(), (2, 4));
    let out = relays[3].0;
    let late = synthetic_at(1, START_S - 20 * 3_600);
    net.publish(3, late[0].clone());
    role.until("the event of the relay out of live", || async {
        sighted(&db, out).await.is_superset(&hex_ids(&late))
    })
    .await;
    assert_eq!(live(), [1, 1, 0, 0]);
    role.tick_rows(&db).await;
    let sql =
        "SELECT relay FROM relay_status WHERE revisit_reason = 'traffic_limit' ORDER BY relay";
    let reasons = db.postgres().query(sql, &[]).await.unwrap();
    let reasons: Vec<i32> = reasons.iter().map(|r| r.get(0)).collect();
    let ids = [2, 3].map(|i: usize| i32::try_from(relays[i].0.0).unwrap());
    assert_eq!(reasons, ids);

    counted(&db, CAP).await;
    role.until("no live relay", || async { live() == [0; 4] })
        .await;
    // Nothing is asked until the next month. What a relay gets meanwhile, which has no live place then either, comes after.
    role.credit.set(0);
    let meanwhile = synthetic_at(1, START_S + 10 * DAY_S);
    net.publish(3, meanwhile[0].clone());
    // 31 days: 2,352 bytes a day hold one live relay and the revisits of three.
    role.skip(27 * DAY_S / STEP_S + 1);
    role.until("the relays of the next month", || async {
        live() == [1, 0, 0, 0]
    })
    .await;
    role.credit.set(CREDIT);
    role.until("the event of the days with no traffic", || async {
        sighted(&db, out).await.is_superset(&hex_ids(&meanwhile))
    })
    .await;
    let steps = role.steps();
    role.stop().await;

    let mut role = Role::start_with(&db, &relays, since, wiring(0, steps)).await;
    role.until("every relay live", || async { live() == [1; 4] })
        .await;
    role.stop().await;
}
