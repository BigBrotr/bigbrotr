"""The pages of v0.10 that read the follow graph: the ranking (`/rank`), then the reach and zaps pages and the
author's rank and follows (below, in their own part).
"""
import sample as S
import web as W
from routes import errors as ER
from web import C, SEP, d, n, q

V10 = "0.10.0"


# ---- the ranking page
# `/rank` (web.md#rank, api.md#res-rank, statistics.md#rank, nip85.md#signing): the run first, then the keys by
# position, a field to find one key, and the estimate from another key. No graph is drawn: the edges are in the export.
# Files: rank.html (NIP-85 publication off), rank-key.html (one key), rank-from.html (the estimate from one key),
# rank-from-not-in-graph.html (404), rank-nip85.html (publication on: served and pushed), rank-no-seeds.html (404,
# the setup line), rank-no-run.html (503: seeds set, no converged run), rank-over-memory.html (503: over the bound).
RUN = dict(run=412, as_of="2026-12-08", started="2026-12-09 00:41:12Z", ended="2026-12-09 00:41:44Z", algorithm=1,
           nodes=6_728_225, listed=6_420_574, dangling=527_115, edges=50_676_898, old_lists=6_035_340, passes=80,
           l1="8.7e-9", floor=81_855, max_score=0.01902,
           seeds_hash="5c1e88a0f4d27b9316e0a1c57f3d92b48e6c0a2d71f95b3e8c4a06d2b7f1e93a")
SEEDS = [S.npub_of(f"seed-{i}") + (nm,) for i, nm in enumerate(
    ["kestrel", "orchid", None, "tamsin", "fjord", "beacon", None, "larch", "pallas", "wren"])]
NAME = {npub: nm for npub, _, nm in SEEDS}
# positions 1 to 20 of the run: (label, profile name, rank, followers)
TOP = [("seed-0", "kestrel", 100, 112_408), ("k2", "halyard", 99, 98_215), ("seed-3", "tamsin", 99, 61_330),
       ("k4", None, 99, 87_902), ("k5", "quill", 99, 54_117), ("seed-1", "orchid", 99, 49_806),
       ("k7", "marten", 99, 71_244), ("k8", "sorrel", 99, 38_510), ("seed-5", "beacon", 99, 35_092),
       ("k10", "tern", 99, 44_871), ("k11", None, 98, 29_604), ("k12", "aster", 97, 52_388),
       ("k13", "corvid", 97, 27_115), ("k14", "skerry", 96, 31_902), ("k15", "fulmar", 95, 24_660),
       ("k16", None, 95, 19_807), ("k17", "gannet", 94, 22_413), ("k18", "linnet", 93, 40_216),
       ("k19", "plover", 93, 17_390), ("k20", "dunlin", 92, 18_844)]
SENTENCE = ("Personalized PageRank over the kind 3 follows that this installation stored, from the point of view of "
            "these seeds. It is an opinion of the seeds.")
CURSOR = "eyJwIjoyMCwiciI6NDEyfQ"
SQL_RUN = ("SELECT run, as_of, seeds_hash, nodes, listed, dangling, edges, old_lists, passes, l1, converged, floor\n"
           "FROM bb.rank_runs\nORDER BY run DESC\nLIMIT 1;")
SQL_KEYS = "SELECT position, rank, pubkey, followers\nFROM bb.rank\nORDER BY position\nLIMIT 20;"


def key_link(npub, name=None):
    short = f'<span class="d" title="{npub}">{npub[:12]}…{npub[-6:]}</span>'
    return W.a(f"/authors/{npub}", short) + (f' <span class="muted">{W.esc(name)}</span>' if name else "")


def name_cell(name):
    return W.esc(name) if name else '<span class="muted">no profile stored</span>'


def seeds_list():
    return '<ul class="seeds">' + "".join(f"<li>{key_link(npub, nm)}</li>" for npub, _, nm in SEEDS) + "</ul>"


def run_block(nip85=None, run=RUN, head="The run", verdict=None):
    r = run
    rows = [
        ("cut", f"insert day {W.day(r['as_of'])}", "the follow lists stored to the end of that day"),
        ("seed keys", f"{d(len(SEEDS))} keys{SEP}hash {W.short(r['seeds_hash'])}" + seeds_list()),
        ("nodes", n(r["nodes"]), "keys of an edge, and the seeds"),
        ("with a stored list", n(r["listed"])),
        ("with no out-edge", n(r["dangling"]), "their score goes back to the seeds"),
        ("edges", n(r["edges"])),
        ("lists older than one year", n(r["old_lists"]), f"{W.pct(r['old_lists'] / r['listed'], 0)} of the stored lists"),
        ("passes", d(r["passes"]), f"the last L1 change {d(r['l1'])}"),
        ("converged", verdict or W.lens("check_status", "ok", "yes"), f"below {d('1e-8')}, at most {d(256)} passes"),
        ("floor", n(r["floor"]), "keys with a score above 1/n: rank 1 or more"),
        ("run", f"{d(r['run'])}{SEP}algorithm {d(r['algorithm'])}{SEP}{W.at(r['started'])} to {W.at(r['ended'])}"),
    ]
    rows = [(k, v, note[0] if note else None, True) for k, v, *note in rows]
    body = W.facts(rows) + W.say(SENTENCE) + (nip85 or "")
    return W.block("run", head, body, aside=f"the newest converged run{SEP}daily, after the follow lists",
                   source=W.src(["bb.rank_runs"], json="/v1/rank", sql=SQL_RUN))


def nip85_off():
    return W.cap(f"NIP-85 publication off: no assertion is signed. {W.a('/config', 'Configuration')}: "
                 "<code>[rank.publish]</code>.")


def keys_block():
    rows = []
    for i, (label, name, rank, foll) in enumerate(TOP, 1):
        npub = S.npub_of(label)[0]
        rows.append([d(i), d(rank), key_link(npub), name_cell(name), n(foll)])
    tbl = W.table([C("Position", "num", k="position"), C("Rank", "num", k="rank"), C("Key", "val"),
                   C("Profile name", "words"), C("Followers", "num", k="followers")], rows, size="mid")
    find = W.form("/rank", [W.field("pubkey", "Find one key", "", "npub1… or 64 hex", wide=True)], "Find")
    body = (find + tbl
            + W.pager(f"positions {d(1)} to {d(20)} of {n(RUN['nodes'])} keys{SEP}{n(RUN['floor'])} above the floor",
                      f"/rank?cursor={CURSOR}")
            + W.cap(f"Rank {d(0)}: no closer to the seeds than a key picked at random (score at most 1/n). Rank {d(100)}: "
                    f"the closest key of the run. Each step is the same factor of score. Followers: the keys whose stored "
                    "list follows this key, in the graph of the run."))
    return W.block("keys", "Keys by position", body, aside="position 1: the largest score; ties by key",
                   source=W.src(["bb.rank"], json="/v1/rank?limit=20", sql=SQL_KEYS))


def from_form(value=""):
    return W.block("from", "From another key",
                   W.form("/rank", [W.field("from", "The point of view of one key", value, "npub1… or 64 hex",
                                            wide=True)], "Estimate")
                   + W.cap(f"The personalized PageRank from that one key over the graph of run {d(RUN['run'])}, estimate "
                           f"by {n(1_000_000)} walks. The same key and run give the same answer."),
                   aside=f"at most {d(2)} at once")


def title(sub=None):
    return W.title("Ranking", json="/v1/rank", sub=sub or [f"run {d(RUN['run'])}", f"cut {W.day(RUN['as_of'])}",
                                                          f"{d(len(SEEDS))} seeds"])


def rank_page():
    body = title() + run_block(nip85_off()) + keys_block() + from_form()
    return W.Page("rank.html", "/rank", "Ranking", body, json="/v1/rank", cli="bigbrotr rank", version=V10,
                  state="the newest converged run, the keys by position; NIP-85 publication off")


def key_page():
    npub = S.npub_of("k1204")[0]
    tbl = W.table([C("Position", "num"), C("Rank", "num"), C("Key", "val"), C("Profile name", "words"),
                   C("Followers", "num")], [[d(1204), d(52), key_link(npub), name_cell("selkie"), n(812)]], size="mid")
    one = W.block("key", "One key", tbl
                  + W.say(f"Score {d('8.9e-5')}: about {d(598)} times the score of a key picked at random. The measured "
                          f"counts of this key (followers, muted by, reports, posts) are on its {W.a(f'/authors/{npub}', 'author page')}, "
                          "first."),
                  source=W.src(["bb.rank"], json=f"/v1/rank?pubkey={npub}",
                               sql=f"SELECT position, rank, score, followers\nFROM bb.rank\nWHERE pubkey = unhex('{S.npub_of('k1204')[1]}');"))
    body = title() + one + run_block(nip85_off())
    return W.Page("rank-key.html", f"/rank?pubkey={npub}", "Ranking: one key", body, json=f"/v1/rank?pubkey={npub}",
                  cli=f"bigbrotr rank {npub}", version=V10, state="one key and the run (the field “Find one key”)")


def from_page():
    est = [("me", S.NAME, 100, "0.1783"), ("f1", "halyard", 81, "0.0094"), ("f2", "quill", 78, "0.0061"),
           ("f3", None, 77, "0.0052"), ("f4", "tamsin", 76, "0.0047"), ("f5", "sorrel", 74, "0.0035"),
           ("f6", "linnet", 73, "0.0031"), ("f7", None, 72, "0.0027")]
    rows = []
    for i, (label, name, rank, score) in enumerate(est, 1):
        npub = S.NPUB if label == "me" else S.npub_of(label)[0]
        rows.append([d(i), d(rank), d(score), key_link(npub), name_cell(name)])
    tbl = W.table([C("Position", "num"), C("Rank", "num"), C("Score", "num"), C("Key", "val"),
                   C("Profile name", "words")], rows, size="mid")
    blk = W.block("estimate", f"From {key_link(S.NPUB, S.NAME)}",
                  W.lede(f"<b>Estimate by {n(1_000_000)} walks</b> over the graph of run {d(RUN['run'])} "
                         f"(cut {W.day(RUN['as_of'])}): {n(6_657_805)} visits.")
                  + tbl
                  + W.cap(f"Median relative error of the score {d('0.5')} % at scores of {d('0.001')} or more, {d('5.4')} % "
                          f"from {d('0.00001')} (measured on a test graph of {d("6.7")} M keys). The rank uses the scale of the run with "
                          "the largest score of this answer. It is the point of view of one key, not the ranking of the run."),
                  aside=f"{d(100)} keys by default, at most {n(1000)}",
                  source=W.src(["bb.rank_runs"], json=f"/v1/rank?from={S.NPUB}",
                               words="no SQL view: serve walks the graph of the run in memory"))
    body = title(["from another key", f"run {d(RUN['run'])}"]) + from_form(S.NPUB) + blk
    return W.Page("rank-from.html", f"/rank?from={S.NPUB}", "Ranking: from another key", body,
                  json=f"/v1/rank?from={S.NPUB}", cli=f"bigbrotr rank --from {S.NPUB}", version=V10,
                  state="the estimate from one key: 1,000,000 walks over the graph of the run")


def from_not_in_graph_page():
    npub = S.npub_of("not-in-graph")[0]
    body = (title(["from another key", f"run {d(RUN['run'])}"]) + from_form(npub)
            + '<div class="state-page">'
            + W.lede(f"<b>Not in the graph of run {d(RUN['run'])}.</b> No stored follow list of the cut follows this key, "
                     "and it is not a seed, so no walk can reach it and none can start from it.")
            + ER.problem({"type": "/docs/problems#not-found", "title": "Not found", "status": 404,
                          "detail": f"not in the graph of run {RUN['run']}", "fix": []})
            + "</div>")
    return W.Page("rank-from-not-in-graph.html", f"/rank?from={npub}", "Ranking: not in the graph", body,
                  json=f"/v1/rank?from={npub}", status=404, version=V10,
                  state="404: a key that is not a node of the graph of the run")


def nip85_page():
    svc = S.npub_of("service-key")[0]
    pub = W.block("nip85", "NIP-85 publication", W.facts([
        ("service key", key_link(svc), "derived from the NIP-85 secret, the algorithm and the seeds hash", True),
        ("where its events go", f"served{SEP}pushed to {d(2)} relays: {W.relay('wss://relay.example.org')}, "
                                f"{W.relay('wss://nos.lol')}", None, True),
        ("stored assertions", n(RUN["floor"]), f"kind {d(30382)}, one per key of the floor of run {d(RUN['run'])}", True),
        ("last signed", W.at(RUN["ended"]), f"created_at {W.at('2026-12-09 00:00:00Z')}: the first second after the cut", True),
    ]) + W.say("Served: the relay interface of this installation answers a <code>REQ</code> by the service key. Pushed: "
               "the same events, with the same ids, go to the listed relays. A key that leaves the floor gets a kind "
               f"{d(5)} in place of its assertion. The kind {d(0)} of the service key names the cut and the floor."),
        aside="<code>surfaces.nip85</code> = <code>served and pushed</code>",
        source=W.src(["bb.rank_runs"], json="/v1/meta", words="the stored count is the floor of the run"))
    body = title() + run_block() + pub + keys_block() + from_form()
    return W.Page("rank-nip85.html", "/rank", "Ranking", body, json="/v1/rank", cli="bigbrotr rank", version=V10,
                  state="NIP-85 publication on: the service key, served and pushed, the stored assertions")


def no_seeds_page():
    body = (W.title("Ranking", json="/v1/rank")
            + '<div class="state-page">'
            + W.notice("note", "No ranking: set <code>[rank] seeds</code>, for example your own key",
                       "A personalized rank is a point of view: the program never chooses whose. With no seed keys there is "
                       "no ranking job and no rank on any surface. The measured counts of each key (followers, muted by, "
                       "reports, posts) stay on the author pages.",
                       f"{W.a('/config', 'Configuration')}: <code>[rank] seeds</code>. Then <code>./bigbrotr config "
                       "env</code> and <code>docker compose up -d</code>; the first run comes after the next closed day.")
            + W.block("setup", "The setup line of status",
                      f'<pre class="code">setup  heartbeat off · ranking off: set [rank] seeds, for example your own key</pre>',
                      source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True))
            + ER.problem({"type": "/docs/problems#not-found", "title": "Not found", "status": 404,
                          "detail": "no ranking: set [rank] seeds, for example your own key", "fix": ["set [rank] seeds"]})
            + "</div>")
    return W.Page("rank-no-seeds.html", "/rank", "Ranking: no seeds", body, json="/v1/rank", status=404, version=V10,
                  state="no seeds: the setup line of status, not an empty table")


def no_run_page():
    last = dict(RUN, run=3, passes=256, l1="2.4e-7", floor=0, started="2026-12-09 00:41:12Z",
                ended="2026-12-09 00:43:02Z")
    verdict = W.lens("check_status", "fail", "no")
    body = (W.title("Ranking", json="/v1/rank", sub=[f"{d(len(SEEDS))} seeds", "no converged run"])
            + W.notice("warn", "No converged run yet",
                       f"The last run stopped after {d(256)} passes with an L1 change of {d('2.4e-7')}, above "
                       f"{d('1e-8')}. A run that does not converge writes no rank, so no key has one. The next run is "
                       f"after the day {W.day('2026-12-09')} closes.", sr="Warning")
            + run_block(run=last, head="The last run", verdict=verdict)
            + ER.problem({"type": "/docs/problems#index-incomplete", "title": "No converged ranking run",
                          "status": 503, "detail": "run 3 did not converge after 256 passes (L1 2.4e-7)",
                          "fix": ["wait for the next run"]}))
    return W.Page("rank-no-run.html", "/rank", "Ranking: no converged run", body, json="/v1/rank", status=503,
                  version=V10, state="seeds set, no converged run: the last run row and the reason")


def over_memory_page():
    nodes, edges = 14_212_480, 131_509_772
    need = 4 * edges + 24 * nodes
    body = (W.title("Ranking", json="/v1/rank", sub=[f"{d(len(SEEDS))} seeds", "over the memory bound"])
            + W.notice("warn", "The follow graph is over the memory bound",
                       f"{n(nodes)} keys and {n(edges)} edges need about {q(f'{need / 1e9:.2f}', 'GB')}; the bound is "
                       f"{q('0.69', 'GB')}, 1/16 of <code>memory</code> ({q(11, 'GB')}). The job counted them before it "
                       f"loaded the graph and did not run.",
                       "Give the installation more memory (<code>[resources] memory</code>). Fewer seeds do not help: the "
                       "graph is the same for any seeds.", sr="Warning")
            + W.block("counts", "The counts", W.facts([
                ("keys", n(nodes), "4 B for the offsets, 4 B for the out-degree and two 8 B scores each", True),
                ("edges", n(edges), "4 B each", True),
                ("need", q(f"{need / 1e9:.2f}", "GB"), None, True),
                ("bound", q("0.69", "GB"), "memory / 16, a fixed share of maintain while seeds are set", True)]),
                source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True))
            + ER.problem({"type": "/docs/problems#index-incomplete", "title": "No converged ranking run",
                          "status": 503, "detail": f"the follow graph is over the memory bound ({nodes} keys, {edges} edges; "
                          f"need {need / 1e9:.2f} GB, bound 0.69 GB)", "fix": ["raise [resources] memory"]}))
    return W.Page("rank-over-memory.html", "/rank", "Ranking: over the memory bound", body, json="/v1/rank", status=503,
                  version=V10, state="the graph over the memory bound: the counts, the need and the bound")


def rank_pages():
    return [rank_page(), key_page(), from_page(), from_not_in_graph_page(), nip85_page(), no_seeds_page(), no_run_page(),
            over_memory_page()]


def pages():
    return rank_pages()
