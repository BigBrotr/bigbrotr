"""The ranking page of v0.10 (`/rank`) and its states, and the parts of the rank that the author page shares: the run,
its line, the figures of one key and the states. The reach, zaps and author rank pages are in routes/graph.py."""
import hashlib
import math

import sample as S
import web as W
from routes.event import break_ways, nothing
from web import C, NB, SEP, a, d, n, q

V10 = RELEASE = "0.10.0"


# ---- the scale (statistics.md#rank): every rank of the specimen comes from its score, never typed by hand
def scaled(s, nodes, s_max):
    """The scaled rank: 0 at or under 1/n, 100 at s_max, else ⌊100 × ln(n × s) / ln(n × s_max)⌋."""
    if s <= 1 / nodes:
        return 0
    if s >= s_max:
        return 100
    return math.floor(100 * math.log(nodes * s) / math.log(nodes * s_max))


for _s, _r in ((1.486e-7, 0), (2.973e-7, 5), (1e-6, 16), (1e-5, 35), (1e-4, 55), (1e-3, 74), (1.902e-2, 100)):
    assert scaled(_s, 6_728_225, 1.902e-2) == _r, (_s, _r)     # the worked values of statistics.md#rank


def score(s, sci=True):
    """One form for every score (web.md#conventions): e-notation with three significant figures, "3.10e-6", so the
    points of a column line up ("1.78e-1" over "9.40e-3")."""
    m, e = f"{s:.2e}".split("e")
    return d(f"{m}e{int(e)}")


# ---- the ranking page
# `/rank` (web.md#rank, api.md#res-rank, statistics.md#rank, nip85.md#signing): the run first, then the keys by
# position, a field to find one key, and the estimate from another key. No graph is drawn: the edges are in the export.
# Files: rank.html (NIP-85 publication off), rank-key.html (one key), rank-from.html (the estimate from one key),
# rank-from-not-in-graph.html (404), rank-nip85.html (publication on: served and pushed), rank-no-seeds.html (404,
# the setup line), rank-no-run.html (503: seeds set, no converged run), rank-over-memory.html (503: over the bound).
# The one run of the specimen: /rank, the author page and the NIP-85 block read it from here. The numbers are the
# measured run 412 of the test corpus graph with the 10 test seeds (statistics.md#rank-seeds, the fixture
# tests/acceptance/data/rank-seeds.tsv, in its order); their seeds hash is be68fc87…fa61, as api.md and nip85.md print.
SEED_HEX = ["c6f7077f1699d50cf92a9652bfebffac05fc6842b9ee391089d959b8ad5d48fd",
            "99894d7779521334cb49913e23381e196a1bb10e5be3eded8e1e9e0803fd866d",
            "3743244390be53473a7e3b3b8d04dce83f6c9514b81a997fb3b123c072ef9f78",
            "ddf03aca85ade039e6742d5bef3df352df199d0d31e22b9858e7eda85cb3bbbe",
            "dd49ba31ece4327b6b66f052a4fdcf193a2f78b8ea70a6de9d2ff9f1b5cf2771",
            "dfcf6ae4111c1bb29d8cd96df8793aeded34f78764b5089da32e0f3edf7a9e2f",
            "d77db3ea22bd8416d3221584f38fe32bdf9eaf3d0d1aeeec93840906b357bdc1",
            "aa55a479ad6934d0fd78f3dbd88515cd1ca0d7a110812e711380d59df7598935",
            "7d2473f4eb255262f97f8bc5cb431997503f2ed3d0b133b1b5e45229fa3b00ff",
            "02d9f5676fffc339ffe94dfab38bebe21ce117c6f1509d9922a82d454f420da2"]
# the run lists its seeds sorted by key, as api.md and nip85.md print them; test keys: no profile name is made up
SEEDS = [S.npub_hex(h) + (None,) for h in sorted(SEED_HEX)]
RUN = dict(run=412, as_of=S.COMPLETE_TO, started="2026-12-09 00:41:12Z", ended="2026-12-09 00:41:44Z", algorithm=1,
           nodes=6_728_225, listed=6_420_574, dangling=527_115, edges=50_676_898, aged_lists=6_035_340, passes=80,
           l1="8.7e-9", converged=True, floor=81_855, max_score=0.01902,
           seeds_hash=hashlib.sha256(b"".join(sorted(bytes.fromhex(h) for _, h, _ in SEEDS))).hexdigest())
assert RUN["seeds_hash"] == "be68fc87747462f452c6b8c0d94caf27a6e33a82d066567260b570d929b7fa61"
T_RUN = "2026-12-09 00:00:00Z"              # T of the run: the first second after the day of as_of (nip85.md#signing)


def rank_of(s, run=RUN):
    return scaled(s, run["nodes"], run["max_score"])


# positions 1 to 20 of the run: (label, profile name, score, followers); the rank comes from the score
TOP = [("seed-0", None, 0.01902, 112_408), ("k2", "halyard", 0.01884, 98_215), ("seed-3", None, 0.01861, 61_330),
       ("k4", None, 0.01843, 87_902), ("k5", "quill", 0.01822, 54_117), ("seed-1", None, 0.01790, 49_806),
       ("k7", "marten", 0.01768, 71_244), ("k8", "sorrel", 0.01741, 38_510), ("seed-5", None, 0.01722, 35_092),
       ("k10", "tern", 0.01698, 44_871), ("k11", None, 0.01574, 29_604), ("k12", "aster", 0.01402, 52_388),
       ("k13", "corvid", 0.01351, 27_115), ("k14", "skerry", 0.01209, 31_902), ("k15", "fulmar", 0.01102, 24_660),
       ("k16", None, 0.01061, 19_807), ("k17", "gannet", 0.00961, 22_413), ("k18", "linnet", 0.00874, 40_216),
       ("k19", "plover", 0.00851, 17_390), ("k20", "dunlin", 0.00752, 18_844)]
assert rank_of(TOP[9][2]) == 99 and TOP[0][2] == RUN["max_score"]   # position 10 has rank 99 (statistics.md#rank)
SENTENCE = ("Personalized PageRank over the kind 3 follows that this installation stored, from the point of view of "
            "these seeds. It is an opinion of the seeds.")
CURSOR = W.cursor([20], "run=412")      # the position of the last row, and the hash of the run and its filter
RUN_COLS = ("run, as_of, seeds, seeds_hash, nodes, listed, dangling, edges, aged_lists, passes, l1, converged, floor,\n"
            "       max_score")
SQL_RUN = f"SELECT {RUN_COLS}\nFROM bb.rank_runs\nWHERE converged = 1\nORDER BY run DESC\nLIMIT 1;"
SQL_LAST = f"SELECT {RUN_COLS}\nFROM bb.rank_runs\nORDER BY run DESC\nLIMIT 1;"
SQL_KEYS = f"SELECT pubkey, position, rank, followers\nFROM bb.rank\nWHERE run = {RUN['run']}\nORDER BY position\nLIMIT 20;"

# ---- the graph over the memory bound: the one source of /rank and the author page
MEMORY_GB = S.MEMORY_GB                     # [resources] memory of this installation
OVER = dict(nodes=14_212_480, edges=131_509_772)
OVER_NEED = (4 * OVER["edges"] + 24 * OVER["nodes"]) / 1e9    # 4 B per edge, 24 B per node (statistics.md#rank)
BOUND = MEMORY_GB / 16
OVER_MEMORY = math.ceil(OVER_NEED * 16)     # the smallest whole GB of memory whose bound holds this graph
assert OVER_NEED > BOUND


def gb(v):
    return q(f"{v:.2f}", "GB")


# ---- the states: one form (web.md#states); /rank adds the HTTP line, the author page the rank_state
APPLY = ["bigbrotr config check", "docker compose restart maintain census"]     # [rank] (config.md#reload)
APPLY_MEMORY = ["bigbrotr config check", "bigbrotr config env", "docker compose up -d"]     # memory: new limits
NO_SEEDS = ("note", "No ranking: set <code>[rank] seeds</code>, for example your own key",
            "A personalized rank is a point of view: the program never chooses whose. With no seed keys there is no "
            "ranking job and no rank on any surface. The first run comes after the next closed day.",
            ['[rank] seeds = ["npub1…"]'] + APPLY)
MEM = f"<code>memory</code>{NB}"            # "memory = 14 GB" never parts at the end of a line
OVER_STATE = ("err", "The follow graph is over the memory bound",
              f"The job counts keys and edges before it loads the graph, and does not run over the bound, 1/16 of "
              f"<code>memory</code>: the counts are below. Fewer seeds do not help: the graph is the same for any seeds. With "
              f"{MEM}={NB}{q(OVER_MEMORY, 'GB')} the bound is {gb(OVER_MEMORY / 16)}, if the machine has that memory.",
              [f'[resources] memory = "{OVER_MEMORY}GB"'] + APPLY_MEMORY)
# The words of web.md#author in place of a rank, by rank_state: the author page shows one line and links /rank,
# which keeps the full notice.
ABSENT = {"no seeds": "no ranking: set <code>[rank] seeds</code>, for example your own key",
          "no converged run": "no converged run yet",
          "over the memory bound": "the follow graph is over the memory bound",
          "not in the graph": "not in the follow graph"}


def state(st, tail=None):
    """A state in the one form: sign, title, reason, Ways forward with one command per line, then its tail line
    (the HTTP status and problem type on /rank, the rank_state on the author page)."""
    kind, lead, reason, ways = st
    return W.notice(kind, lead, reason, ways=ways) + (W.cap(tail) if tail else "")


def http(status, typ, *more):
    return f"HTTP {d(status)} <code>{typ}</code>" + "".join(f"{SEP}{m}" for m in more)


key_link = W.key_cell          # the one key component of every table


def seeds_list():
    return '<ul class="seeds">' + "".join(f"<li>{key_link(npub, nm)}</li>" for npub, _, nm in SEEDS) + "</ul>"


def run_block(nip85=None, run=RUN, head="The run", aside="the newest converged run", sql=SQL_RUN):
    r = run
    done = r["converged"]
    rows = [
        ("cut", f"insert day {W.day(r['as_of'])}", "the follow lists stored to the end of that day"),
        ("seed keys", f"{d(len(SEEDS))}{NB}keys{SEP}hash{NB}{W.short(r['seeds_hash'])}" + seeds_list()),
        ("nodes", n(r["nodes"]), "keys of an edge, and the seeds"),
        ("with a stored list", n(r["listed"]), "nodes whose follow list at the cut is stored with its tags"),
        ("with no out-edge", n(r["dangling"]), "their score goes back to the seeds"),
        ("edges", n(r["edges"])),
        ("lists older than one year", n(r["aged_lists"]), f"{W.pct(r['aged_lists'] / r['listed'], 0)} of the stored lists"),
        ("passes", d(r["passes"]), f"the last L1 change {d(r['l1'])}"),
        # a run that did not converge is a temporary state (the next run may): the warn lens, as its notice
        ("converged", W.lens("verdict", "ok", "yes") if done else W.lens("verdict", "warn", "no"),
         f"below {d('1e-8')}, at most {d(256)} passes"),
        ("floor", n(r["floor"]), f"keys with a score above 1/n; a key just above it can still have rank{NB}{d(0)}")
        if done else ("floor", W.unknown("no rank was written"), "a run that does not converge writes no rank"),
    ] + ([("largest score", score(r["max_score"]), "the key at rank 100")] if done else []) + [
        ("run", f"{d(r['run'])}{SEP}algorithm {d(r['algorithm'])}{SEP}{W.at(r['started'])} to {W.at(r['ended'])}"),
    ]
    rows = [(k, v, note[0] if note else None, True) for k, v, *note in rows]
    body = W.facts(rows) + W.say(SENTENCE) + (nip85 or "")
    return W.block("run", head, body, aside=f"{aside}{SEP}daily, after the follow lists",
                   source=W.src(["bb.rank_runs"], json="/v1/rank", sql=sql))


def run_line(r=RUN):
    """The run of a rank printed beside it (web.md#author, statistics.md#rank-and-rank_runs): cut, seeds and hash,
    nodes, with a stored list, with no out-edge, edges, passes, converged. Each value keeps its noun on its line:
    the line breaks only after a dot."""
    def glue(text):
        return text.replace(" ", NB)
    items = [f"Run{NB}{d(r['run'])}", f"{glue('cut insert day')}{NB}{W.day(r['as_of'])}",
             a('/rank', f"seeds:{NB}{d(len(SEEDS))}{NB}keys"), f"hash{NB}{W.short(r['seeds_hash'])}",
             f"{n(r['nodes'])}{NB}nodes", f"{n(r['listed'])}{NB}{glue('with a stored list')}",
             f"{n(r['dangling'])}{NB}{glue('with no out-edge')}", f"{n(r['edges'])}{NB}edges",
             f"{d(r['passes'])}{NB}passes", "converged."]
    return W.say(SEP.join(items))


def key_figs(s, position, label="The rank of one key"):
    """The figures of one key of the run: the same on /rank?pubkey= and on the author page."""
    # the value is the figure; "of 100" is its unit, small, as "times" beside "Over 1/n"
    return W.figs([("Rank", f'{n(rank_of(s))} <span class="unit">of{NB}{d(100)}</span>', "0 at or under 1/n, 100 at the top"),
                   ("Position", n(position), f"of {n(RUN['nodes'])} nodes"),
                   ("Score", score(s), "personalized PageRank"),
                   ("Over 1/n", f'{n(round(RUN["nodes"] * s))} <span class="unit">times</span>',
                    "the score of a key picked at random")], label)


def nip85_off():
    return W.cap(f"NIP-85 publication off: no assertion is signed. {W.a('/about', 'About')} "
                 "says what this installation publishes.")


def npub_label(label):
    """A key of the specimen: "seed-i" is the seed of the fixture at line i, any other label a made-up key."""
    return S.npub_hex(SEED_HEX[int(label[5:])])[0] if label.startswith("seed-") else S.npub_of(label)[0]


def keys_block():
    rows = [[key_link(npub_label(label), name), d(i), d(rank_of(s)), n(foll)]
            for i, (label, name, s, foll) in enumerate(TOP, 1)]
    tbl = W.table([C("Key and profile name", "key"), C("Position", "num", k="position"), C("Rank", "num", k="rank"),
                   C("Followers", "num", k="followers")], rows)
    find = W.form("/rank", [W.field("pubkey", "Find one key", "", "npub1… or 64 hex", wide=True)], "Find")
    body = (find + tbl
            + W.pager(f"positions {d(1)} to {d(20)} of {n(RUN['nodes'])} keys{SEP}{n(RUN['floor'])} above the floor",
                      f"/rank?cursor={CURSOR}")
            + W.cap(f"Rank {d(0)}: no closer to the seeds than a key picked at random (score at most 1/n). Rank {d(100)}: "
                    f"the closest key of the run. Each step is the same factor of score. Followers: the keys whose stored "
                    "list follows this key, in the graph of the run."))
    return W.block("keys", "Keys by position", body, aside="position 1: the largest score; ties by key",
                   source=W.src(["bb.rank"], json="/v1/rank?limit=20", sql=SQL_KEYS))


def from_form(value="", primary=True):
    """The field "From another key". On a page whose main form is "Find one key" its button is not primary."""
    form = W.form("/rank", [W.field("from", "The point of view of one key", value, "npub1… or 64 hex", wide=True)],
                  "Estimate")
    if not primary:
        form = form.replace('class="btn primary"', 'class="btn"', 1)
    return W.block("from", "From another key",
                   form + W.cap(f"The personalized PageRank from that one key over the graph of run {d(RUN['run'])}, "
                                f"estimate by {n(1_000_000)} walks. The same key and run give the same answer."),
                   aside=f"at most {d(2)} estimates run at once")


def title(sub=None):
    return W.title("Ranking", json="/v1/rank", sub=sub or [f"run {d(RUN['run'])}", f"cut insert day {W.day(RUN['as_of'])}",
                                                          f"{d(len(SEEDS))} seeds"])


RANK_SHARE = (f"Personalized PageRank over the stored follow lists, from the point of view of {len(SEEDS)} seeds: {RUN['nodes']:,} keys. "
              f"Run {RUN['run']}, data to {S.COMPLETE_TO}.")


def rank_page():
    body = title() + run_block(nip85_off()) + keys_block() + from_form(primary=False)
    return W.Page("rank.html", "/rank", "Ranking", body, place="Rank", json="/v1/rank", cli="bigbrotr rank",
                  operator=False, public=True,
                  description=RANK_SHARE,
                  state="the newest converged run, the keys by position; NIP-85 publication off")


def key_page():
    npub, hx = S.npub_of("k1204")
    one = W.block("key", f"One key: {key_link(npub, 'selkie')}",
                  key_figs(8.9e-5, 1_414)
                  + W.facts([("followers", n(812), "the keys whose stored list follows it, in the graph of the run", True)])
                  + run_line()
                  + W.say(f"The measured counts of this key (followers, muted by, reports, notes) are on its "
                          f"{W.a(f'/authors/{npub}', 'author page')}, first. The whole run is on "
                          f"{W.a('/rank', 'the ranking')}."),
                  source=W.src(["bb.rank", "bb.rank_runs"], json=f"/v1/rank?pubkey={npub}",
                               sql=f"SELECT position, rank, score, followers\nFROM bb.rank\nWHERE run = {RUN['run']} "
                                   f"AND pubkey = unhex('{hx}');\n\n" + SQL_RUN))
    # one key with the run line, as on the author page: the whole run is on /rank, one link away
    body = title() + one
    return W.Page("rank-key.html", f"/rank?pubkey={npub}", "Ranking: one key", body, place="Rank", json=f"/v1/rank?pubkey={npub}",
                  cli=f"bigbrotr rank {npub}", operator=False, public=True,
                  description=RANK_SHARE, state="one key and the line of its run (the field “Find one key”)")


FROM_LIMIT = 10


def from_page():
    est = [("me", S.NAME, 0.1783), ("f1", "halyard", 0.0094), ("f2", "quill", 0.0061), ("f3", None, 0.0052),
           ("f4", "tamsin", 0.0047), ("f5", "sorrel", 0.0035), ("f6", "linnet", 0.0031), ("f7", None, 0.0027),
           ("f8", "wren", 0.0024), ("f9", None, 0.0021)]
    s_max = est[0][2]                       # the rank of an answer: n of the run, s_max of the answer
    rows = [[key_link(S.NPUB if label == "me" else S.npub_of(label)[0], name), d(i),
             d(scaled(s, RUN["nodes"], s_max)), score(s, sci=True)] for i, (label, name, s) in enumerate(est, 1)]
    assert len(rows) == FROM_LIMIT
    tbl = W.table([C("Key and profile name", "key"), C("Position", "num", k="position"), C("Rank", "num", k="rank"),
                   C("Score", "num", k="score")], rows)
    path = f"/rank?from={S.NPUB}"
    blk = W.block("estimate", f"From {key_link(S.NPUB, S.NAME)}",
                  W.lede(f"<b>Estimate by {n(1_000_000)} walks</b> over the graph of run {d(RUN['run'])} "
                         f"(cut{NB}insert day {W.day(RUN['as_of'])}): {n(6_657_805)} visits.")
                  + tbl
                  + W.pager(f"positions {d(1)} to {d(FROM_LIMIT)}{SEP}limit {d(FROM_LIMIT)}; by default {d(100)}, "
                            f"at most {n(1000)}", path, next_text=f"Show {d(100)}")
                  + W.cap(f"Median relative error of the score {q('0.5', '%')} at scores of {d('1e-3')} or more, "
                          f"{q('5.4', '%')} from {d('1e-5')} (measured on a test graph of {q('6.7', 'M')} keys). "
                          "The rank uses the scale of the run with the largest score of this answer. It is the point of "
                          "view of one key, not the ranking of the run."),
                  aside="the largest score first",
                  source=W.src([], json=f"/v1/rank?from={S.NPUB}&limit={FROM_LIMIT}",
                               words=f"serve walks the graph of run {d(RUN['run'])} in memory: no view "
                                     f"holds{NB}the{NB}answer"))
    body = title(["from another key", f"run {d(RUN['run'])}"]) + from_form(S.NPUB) + blk
    return W.Page("rank-from.html", f"{path}&limit={FROM_LIMIT}", "Ranking: from another key", body, place="Rank",
                  json=f"/v1/rank?from={S.NPUB}&limit={FROM_LIMIT}",
                  cli=f"bigbrotr rank --from {S.NPUB} --limit {FROM_LIMIT}", operator=False, public=True, description=RANK_SHARE,
                  state="the estimate from one key: walks over the graph of the run")


def from_not_in_graph_page():
    npub = S.npub_of("not-in-graph")[0]
    st = ("note", nothing(f"Not in the graph of run {d(RUN['run'])}"),
          "This key follows no one in a follow list stored at the cut, no such list follows it, and it is not a seed. So "
          "it is not a node of the graph, and no walk can start from it. Its stored events, if there are any, are on "
          "its author page.",
          [f"bigbrotr author {npub}", "bigbrotr rank"])
    note = state(st, http(404, "not-found", a(f"/authors/{npub}", "author page of this key")))
    i = note.index('class="ways"')
    note = note[:i] + break_ways(note[i:], npub)       # the long key breaks at its middle, in the command only
    body = title(["from another key", f"run {d(RUN['run'])}"]) + note + from_form(npub)
    return W.Page("rank-from-not-in-graph.html", f"/rank?from={npub}", "Ranking: not in the graph", body, place="Rank",
                  json=f"/v1/rank?from={npub}", status=404, operator=False, public=True,
                  state="404: a key that is not a node of the graph of the run")


def nip85_page():
    svc = S.npub_of("service-key")[0]
    pub = W.block("nip85", "NIP-85 publication", W.facts([
        ("service key", key_link(svc), "derived from the NIP-85 secret, the algorithm and the seeds hash", True),
        ("where its events go", f"served{SEP}pushed to {d(2)} relays" + '<ul class="seeds">'
                                + "".join(f"<li>{W.relay(u)}</li>" for u in ("wss://relay.example.org", "wss://nos.lol"))
                                + "</ul>", None, True),
        ("stored assertions", n(RUN["floor"]), f"kind {d(30382)}, one per key of the floor of run {d(RUN['run'])}", True),
        ("created_at", W.at(T_RUN), f"of each assertion of run {d(RUN['run'])}: T of the run, the first second after "
                                    "the cut", True),
    ]) + W.say("Served: the relay interface of this installation answers a <code>REQ</code> by the service key. Pushed: "
               "the same events, with the same ids, go to the listed relays. A key that leaves the floor gets a kind "
               f"{d(5)} in place of its assertion. The kind {d(0)} of the service key names the cut and the floor."),
        aside="<code>surfaces.nip85</code> = <code>served and pushed</code>",
        source=W.src(["bb.rank_runs"], json="/v1/meta",
                     sql=f"SELECT run, as_of, floor, service_key\nFROM bb.rank_runs\nWHERE run = {RUN['run']};"))
    body = title() + run_block() + pub + keys_block() + from_form(primary=False)
    return W.Page("rank-nip85.html", "/rank", "Ranking", body, place="Rank", json="/v1/rank", cli="bigbrotr rank",
                  operator=False, public=True,
                  description=RANK_SHARE,
                  state="NIP-85 publication on: the service key, served and pushed, the stored assertions")


def no_seeds_page():
    body = (W.title("Ranking", json="/v1/rank", sub=["no seed keys", "no ranking job"])
            + state(NO_SEEDS, http(404, "not-found", a("/config", "Configuration")))
            + W.block("setup", "The setup line of status",
                      '<pre class="code">setup  heartbeat off · ranking off: set [rank] seeds, for example your own key</pre>',
                      source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True)))
    return W.Page("rank-no-seeds.html", "/rank", "Ranking: no seeds", body, place="Rank", json="/v1/rank", status=404,
                  state="no seeds: the setup line of status, not an empty table")


def no_run_page():
    last = dict(RUN, run=3, converged=False, passes=256, l1="2.4e-7", floor=None, max_score=None,
                ended="2026-12-09 00:43:02Z")
    st = ("warn", "No converged run yet",
          f"Run {d(last['run'])} stopped after {d(256)} passes with an L1 change of {d(last['l1'])}, above {d('1e-8')}. "
          f"A run that does not converge writes no rank, and no run has converged yet, so no key has one. Once one "
          f"has, a later run that does not converge changes nothing: the newest converged run stays in force, and "
          f"status prints the last run with its passes and <code>converged: false</code>. No alert fires: the next run "
          f"starts from a newer cut, when the insert day {W.day('2026-12-09')} closes; nothing in the configuration "
          f"changes this.",
          ["bigbrotr rank", "bigbrotr status"])
    body = (W.title("Ranking", json="/v1/rank", sub=[f"{d(len(SEEDS))} seeds", "no converged run"])
            + state(st, http(503, "index-incomplete", a("/status", "status page")))
            + run_block(run=last, head="The last run", aside="the newest run: it did not converge", sql=SQL_LAST))
    return W.Page("rank-no-run.html", "/rank", "Ranking: no converged run", body, place="Rank", json="/v1/rank", status=503,
                  state="seeds set, no converged run: the last run row and the reason")


def over_memory_page():
    body = (W.title("Ranking", json="/v1/rank", sub=[f"{d(len(SEEDS))} seeds", "over the memory bound"])
            + state(OVER_STATE, http(503, "index-incomplete", a("/status", "status page")))
            + W.block("counts", "The counts", W.facts([
                ("keys", n(OVER["nodes"]), "4 B for the offsets, 4 B for the out-degree and two 8 B scores each", True),
                ("edges", n(OVER["edges"]), "4 B each", True),
                ("need", gb(OVER_NEED), None, True),
                ("bound", gb(BOUND), f"{MEM}/{NB}16 ({q(MEMORY_GB, 'GB')}), a fixed share of maintain while "
                                     "seeds are set", True)]),
                source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True)))
    return W.Page("rank-over-memory.html", "/rank", "Ranking: over the memory bound", body, place="Rank", json="/v1/rank", status=503,
                  state="the graph over the memory bound: the counts, the need and the bound")


def rank_pages():
    return [rank_page(), key_page(), from_page(), from_not_in_graph_page(), nip85_page(), no_seeds_page(), no_run_page(),
            over_memory_page()]


def pages():
    return rank_pages()
