#!/usr/bin/env python3
"""PreToolUse hook for Bash, Edit and Write: deny a call that can change a protected path.

The protected paths are the Edit(...) deny rules of .claude/settings.json: that list is their only home. A rule on
an absolute path (Edit(//...): a host path outside the repository) is left to Claude Code and the file system.
Edit and Write: denied when the file is on a protected path, at any depth (a worktree too).
Bash: the command is split at ;, &, |, && and || outside quotes, as the shell splits it. A part that names a
protected path passes only when it is a known read-only command (ls, cat, grep, cut, sort, sed -n with no w or
e command, awk with no print into a file or a command and no system(), ...; after do, then, else, time,
timeout N, taskset or a parenthesis), the run of a script in tools/, of a held-out check or of a project program
(cargo test or run, gates/, the built binary), and redirects no output into a protected path; -i is in place
only for sed and perl, -o a write only for sort; a quoted text with no protected path is not looked at.
Also denied: rm, mv or a git restore of a parent directory, cd into one or into a protected path, and a change
of core.hooksPath to anything but tools/hooks (any case of the key, also by GIT_CONFIG_* words). And the
Bash(...) deny rules of the same file, each command part matched as Claude Code matches it (* is any text), with
and without its leading VAR=value words, in any letter case. The self-test checks every rule; the commands
that the texts tell agents to run (AGENTS.md, docs/LOOP.md, .claude/agents) are checked against it: none is
denied. A parent directory (tests, tools, .claude, ...) counts only as a repository path: relative to the repository root
(the commands run there), or absolute under a repository root (CLAUDE_PROJECT_DIR, a .claude/worktrees/<name>
worktree, a directory with .git); crates/store/tests or target/debug/tests is not tests. An absolute path
under no known root keeps the suffix match. Text after --body, --title or -m is
not looked at; a report that names a protected path goes through --body-file.
Read as commands too: $(...), `...`, <(...), >(...), the text of sh -c, bash -c and eval, and a heredoc body,
unless the heredoc is plain data: the input of cat or tee, or of gh with --body-file - or -F -, on a line with no
pipe (a report with git tag lines in it). Denied: a variable that reaches a core tool (tools/gate, merge-train,
promote, tick, profile), any name: VAR=value words or env with an option on its own command, or before it in the
shell text export, unset, source, set -a, declare -x, or an assignment to a variable already in the environment.
The user's cargo home (~/.cargo, $HOME/.cargo) is no repository path; only its config files stay protected.
Tags, one rule: git (any path, behind any word) with a tag word is denied unless it lists or reads (tagging()).
Input: the hook JSON on stdin. Output: a deny decision as JSON, or nothing. An error blocks the call (exit 2).
This is not a sandbox: a command that reaches the path without naming it passes.
Test: .claude/hooks/protect-tests.py --self-test (also the 21 real commands of SEEN; three stay denied)
"""
import fnmatch
import json
import os
import pathlib
import re
import shlex
import sys

RULES = json.loads((pathlib.Path(__file__).resolve().parent.parent / "settings.json").read_text(encoding="utf-8"))["permissions"]["deny"]
PROTECTED = [re.sub(r"^\**/|/\*\*$", "", r[5:-1]) for r in RULES if r.startswith("Edit(") and not r.startswith("Edit(//")]
COMMANDS = [r[5:-1] for r in RULES if r.startswith("Bash(")]
PARENTS = sorted({"/".join(p.split("/")[:n]) for p in PROTECTED for n in range(1, len(p.split("/")))})
READ_ONLY = re.compile(r"((sh |bash |python3 )?(\S*/)?tools/[\w-]+( |$)|((sh|bash)( -\w+)* |python3 )?(\S*/)?tests/acceptance/[\w./*-]+( |$)"
                       r"|git config (--local )?core\.hooksPath tools/hooks/?\s*$|cargo (test|run|nextest|bench)\b|gates/\S+|tests/load/\S+|(\S*/)?target/(debug|release)/bigbrotr\b"
                       r"|(ls|cat|head|tail|wc|grep|rg|find|test|\[|diff|cmp|jq|stat|sort|cut|tr|for|sed -n|awk|git (diff|log|show|status|add|commit|blame|ls-files|ls-tree))\b)")
WRITES = re.compile(r"--output|-delete|-exec|-ok|-fprint|-fls\b|--pre\b|--in-place|^(sed|perl)\b.*\s-[a-zA-Z]*i|^sort\b.*\s(-[a-zA-Z]*o|--o)"
                    r"|^awk\b.*\s(-f\b|--f)")  # -i: in place; find -fprint, -okdir, rg --pre; an awk program in a file is not read
PROGRAM = {"sed": re.compile(r"(^|[;{}\s\d$/!'\"])[wWe]\b"),            # a sed script that writes a file or runs one
           "awk": re.compile(r"\bprintf?\b[^;}]*[>|]|\bsystem\s*\(")}  # an awk program that prints into a file or a command
LEAD = re.compile(r"^\s*(\(\s*|\{\s*|(do|then|else|time|nice|timeout \d+\w?|taskset -c \S+)\s+)+")  # words before the command
REDIRECT = re.compile(r">+\s*(\S+)")  # its target: a write only into a protected path counts
QUOTED = re.compile(r"'[^']*'|\"(\\.|[^\"\\])*\"")  # a quoted text
WHOLE_DIR = re.compile(r"^(rm|mv|git (rm|mv|checkout|restore|clean))\b")  # then a parent directory as one of its words
HOOKS_PATH = re.compile(r"core\.hooksPath(=|\s+)(?!['\"]?tools/hooks/?['\"]?(\s|$))\S|--unset\S*\s+core\.hooksPath", re.I)
TEXT = re.compile(r"""(--body|--title|--message|--notes|--comment|-[mbt])[ =]('[^']*'|"(\\.|[^"\\])*")""")  # a text argument
NO_FILE = re.compile(r"\d?>&\d|[012&]?>\s*/dev/null")  # redirects that write no file
# Leading VAR=value words, a value quoted or not. Possessive (*+, ++): with plain * a long text full of quotes was tried
# in every split, and the hook ran into its time limit, which blocks the call (2026-12-23, a command of 3 kB).
ENV = re.compile(r"""^\s*+(\w++=(\\.|'[^']*'|"(\\.|[^"\\])*"|\S)*+\s++)*+""")
HEREDOC = re.compile(r"<<-?[ \t]*(['\"]?)(\w+)\1([^\n]*)\n(.*?)\n[ \t]*\2[ \t]*(?=\n|$)", re.S)  # group 4: its body
CARGO_HOME = re.compile(r"(~|\$HOME|\$\{HOME\}|%s)/\.cargo(?!/config)" % re.escape(os.path.expanduser("~")))  # the user's, not a repository's
SUBSTITUTED = re.compile(r"\$\(((?:[^()]|\([^()]*\))*)\)|`([^`]*)`|[<>]\(((?:[^()]|\([^()]*\))*)\)")  # $(...), `...`, <(...), >(...) run
CORE_TOOL = re.compile(r"^(\S*/)?tools/(gate|merge-train|promote|tick|profile)$")  # the core tools: a variable set before one is denied
WRAPPERS = {"env", "command", "exec", "nohup", "nice", "time", "timeout", "taskset", "setsid", "stdbuf", "sh", "bash", "python3", "sudo"}
SETTERS = {"export", "unset", "source", "."}  # each changes the environment of the commands after it
SHELLS = {"sh", "bash", "dash", "zsh", "ksh"}
GIT_ARG = {"-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"}  # a global option of git with its own word
TAG_LIST = re.compile(r"^(-l|--list|-n\d*|-v|--verify|--(no-)?contains|--(no-)?merged|--points-at)(=|$)")  # git tag lists or reads
TAG_WRITE = {"-a", "-s", "-f", "-d", "-m", "-F", "-u", "-e", "--annotate", "--sign", "--force", "--delete", "--message", "--file", "--local-user", "--edit"}
READ_GIT = {"fetch", "log", "show", "show-ref", "rev-parse", "rev-list", "for-each-ref", "ls-remote", "describe", "diff", "cat-file", "name-rev", "merge-base"}
REASON = ("This call can change a protected path: the owner's checks, gate, hooks and settings. Do not work around it. "
          "Run commands from the repository root. A report that names such a path: pass the text with --body-file. "
          "If a check looks wrong, stop and report the conflict in the PR.")


def repo_path(path):
    """The path relative to its repository root, or None for an absolute path under no known root."""
    p = path.strip("\"'")
    while p.startswith("./"):
        p = p[2:]
    p = p.rstrip("/")
    if not p.startswith("/"):
        return p
    tree = re.match(r".*/\.claude/worktrees/[^/]+(?:/(.*))?$", p)
    if tree:
        return tree.group(1) or ""
    project = os.environ.get("CLAUDE_PROJECT_DIR", "").rstrip("/")
    if project and (p == project or p.startswith(project + "/")):
        return p[len(project):].lstrip("/")
    parts = p.split("/")
    for n in range(len(parts) - 1, 1, -1):
        if os.path.exists("/".join(parts[:n]) + "/.git"):
            return "/".join(parts[n:])
    return None


def names(path, dirs, inside=True):
    """path is one of dirs (inside: or in one), as a repository path; an unknown absolute path: by its end."""
    rel = repo_path(path)
    if rel is None:
        return any(("/" + path.strip("\"'").rstrip("/")).endswith("/" + d) for d in dirs)
    return any(rel == d or inside and rel.startswith(d + "/") for d in dirs)


def words(part):
    try:
        return shlex.split(part)
    except ValueError:
        return part.split()


def on_path(path):
    path = CARGO_HOME.sub(r"\1/cargo-home", path)
    return any(("/" + path).endswith("/" + p) or "/%s/" % p in "/" + path for p in PROTECTED)


def rule_hit(part):  # a Bash(...) deny rule of the settings matches the part, with or without its VAR=value words
    texts = {part.strip().lower(), ENV.sub("", part).strip().lower()}
    return any(fnmatch.fnmatchcase(t, rule.lower()) for t in texts for rule in COMMANDS)


def tagging(part):
    """One rule for tags: a part whose words hold git (any path, after any word) and a tag word is denied unless it
    lists or reads. The tag words: the git subcommand tag with a name or a write flag (no list flag: -l, --list, -n,
    --contains, --merged, --points-at, -v); a push with an option that holds "tag", --mirror, or a refspec side under
    refs/tags/, with a *, or named v<digits>; refs/tags/ in any other git command but a read (log, show, describe,
    ...); a -c value or a git config key alias.* or push.followTags. Also gh api that writes a release or a tag ref,
    and gh api graphql with a mutation or a file input."""
    w = words(part)
    if w[:2] == ["gh", "api"]:
        fields = [w[n + 1] for n, a in enumerate(w[:-1]) if a in ("-f", "-F", "--field", "--raw-field")] + \
            [a.split("=", 1)[1] for a in w if a.startswith(("--field=", "--raw-field="))]
        if "graphql" in w:  # a query from a file is not read
            return "--input" in w or any("mutation" in a.lower() for a in w) or any(re.match(r"\w+=@", f) for f in fields)
        method = [w[n + 1] for n, a in enumerate(w[:-1]) if a in ("-X", "--method")] + [a[2:] for a in w if re.match(r"-X\w", a)] + \
            [a.split("=", 1)[1] for a in w if a.startswith("--method=")]
        writes = bool(fields) or "--input" in w or any(m.upper() != "GET" for m in method)
        return writes and any(re.search(r"releases|git/refs|git/tags|refs/tags", a) for a in w)
    g = next((n for n, a in enumerate(w) if os.path.basename(a) == "git"), None)
    if g is None:
        return False
    i, values = g + 1, []
    while i < len(w) and w[i].startswith("-"):
        values += w[i + 1:i + 2] if w[i] in GIT_ARG else [w[i]]
        i += 2 if w[i] in GIT_ARG else 1
    sub, args = (w[i], w[i + 1:]) if i < len(w) else ("", [])
    if any(re.search(r"^(--config-env=)?alias\.|followtags", v, re.I) for v in values):
        return True
    if sub == "tag":
        write = any(a.split("=")[0] in TAG_WRITE or re.match(r"^-[a-zA-Z]*[asfdmFue]", a) and not TAG_LIST.match(a) for a in args)
        return write or not any(TAG_LIST.match(a) for a in args) and any(not a.startswith("-") for a in args)
    if sub == "push":
        side = lambda x: x.startswith("refs/tags") or "*" in x and not x.startswith("refs/heads/") or re.fullmatch(r"v\d+(\.\d+)*", x)
        refs = [a for a in args if not a.startswith("-")][1:]
        return any("tag" in a.lower() or a == "--mirror" for a in args if a.startswith("-")) or \
            any(side(x) for r in refs for x in r.lstrip("+").split(":"))
    if sub == "config":
        return any(re.search(r"^alias\.|followtags", a, re.I) for a in args)
    return sub not in READ_GIT and any("refs/tags" in a for a in args)


def exports(part):
    """The part changes the environment of the commands after it: export, unset, source, ., set -a, declare -x, or an
    assignment alone to a variable that is already in the environment (PATH, HOME, ...: the shell passes it on)."""
    w = words(LEAD.sub("", part))
    if not w:
        return False
    if w[0] in ("declare", "typeset"):
        return any(re.match(r"^-\w*x", x) for x in w[1:])
    if w[0] == "set":
        return any(re.match(r"^-[a-zA-Z]*a", x) for x in w[1:]) or "allexport" in w
    return w[0] in SETTERS or all(re.match(r"\w+=", x) for x in w) and \
        any(x.split("=")[0] in os.environ for x in w)


def core_prefix(part):
    """The words in front of a core tool that the part runs (behind env, sh, bash, python3, timeout, ...); None: no core tool."""
    w, i = words(LEAD.sub("", part)), 0
    while i < len(w) and (w[i] in WRAPPERS or w[i].startswith("-") or re.match(r"\w+=|\d+\w?$", w[i])):
        i += 1
    return w[:i] if i < len(w) and CORE_TOOL.match(w[i]) else None


def sets_core(split):
    """A variable reaches a core tool: a VAR=value word or env with an option on the tool's own command, or an
    exports() part before it in the same command list. An assignment elsewhere (after the tool, before another
    command, in a heredoc that an interpreter reads) is not looked at."""
    before = False
    for part in split:
        prefix = core_prefix(part)
        if prefix is not None and (before or any(re.match(r"\w+=", x) for x in prefix) or
                                   "env" in prefix and any(x.startswith("-") for x in prefix[prefix.index("env") + 1:])):
            return True
        before = before or exports(part)
    return False


def shell_text(part):
    """The command text of sh -c '...', bash -lc "...", eval ...: it runs, so it is read as a command."""
    w = words(LEAD.sub("", ENV.sub("", part)))
    for n, a in enumerate(w):
        k = n + 1
        while os.path.basename(a) in SHELLS and k < len(w) - 1 and w[k].startswith("-"):
            if re.match(r"^-\w*c\w*$", w[k]):
                return w[k + 1]
            k += 1
        if a == "eval":
            return " ".join(w[n + 1:])
    return None


def can_change(part):
    if HOOKS_PATH.search(part) or rule_hit(part):
        return True
    part = LEAD.sub("", ENV.sub("", part))
    if tagging(part):
        return True
    if part.split()[:1] == ["sed"] and re.search(r"[wW]\s*['\"]?(\S*/)?(%s)\b" % "|".join(map(re.escape, PROTECTED)), part):
        return True  # sed w with or without a space before its file
    program = PROGRAM.get(part.split()[0] if part.split() else "")
    if program and any(p in part for p in PROTECTED) and any(program.search(q.group(0)) for q in QUOTED.finditer(part)):
        return True
    part = QUOTED.sub(lambda m: m.group(0) if any(p in m.group(0) for p in PROTECTED) else "''", part)
    cd = re.match(r"cd\s+[\"']?([^\s\"']+)", part)
    if cd and names(cd.group(1), PARENTS, inside=False) or cd and names(cd.group(1), PROTECTED):
        return True
    if WHOLE_DIR.match(part.strip()) and any(names(w, PARENTS, inside=False) for w in words(part)[1:] if not w.startswith("-")):
        return True
    if not any(path in part for path in PROTECTED):
        return False
    into = any(any(p in t for p in PROTECTED) for t in REDIRECT.findall(part))
    return into or bool(WRITES.search(part)) or not READ_ONLY.match(part)


def parts(command):
    """The parts of a command between ;, &, |, && and || that stand outside quotes (as the shell splits them)."""
    held = []
    masked = QUOTED.sub(lambda m: held.append(m.group(0)) or "\0%d\0" % (len(held) - 1), command)
    return [re.sub(r"\0(\d+)\0", lambda m: held[int(m.group(1))], p) for p in re.split(r"&&|\|\||[;|&\n]", masked)]


def plain_data(command, m):
    """A heredoc whose body nothing runs: the input of cat or tee, or of gh with --body-file - or -F -, on a line with
    no pipe. Any other heredoc (python3 -, bash, sh, node, a pipe into one of them, ...) is read as commands; the body
    of one that a shell reads is also checked as a command of its own."""
    line = command[command.rfind("\n", 0, m.start()) + 1:m.start()] + "<<" + m.group(2) + m.group(3)
    if re.search(r"(?<!\|)\|(?!\|)", QUOTED.sub("''", line)):
        return False
    w = words(LEAD.sub("", ENV.sub("", next(p for p in parts(line) if "<<" in p))))
    reads = lambda n: n < len(w) - 1 and w[n + 1] == "-"
    return w[:1] in (["cat"], ["tee"]) or w[:1] == ["gh"] and any(a == "--body-file=-" or a in ("--body-file", "-F") and reads(n) for n, a in enumerate(w))


def denied(command):
    command = CARGO_HOME.sub(r"\1/cargo-home", command)
    shell = lambda m: any(os.path.basename(x) in SHELLS for x in words(m.string[m.string.rfind("\n", 0, m.start()) + 1:m.start()] + m.group(3)))
    inner = [m.group(4) for m in HEREDOC.finditer(command) if shell(m)]  # a body that a shell reads is a command
    bare = HEREDOC.sub(lambda m: "<<" + m.group(2) + m.group(3), command)  # the shell text alone
    if sets_core(parts(NO_FILE.sub("", TEXT.sub(r"\1", bare)))):
        return True  # a variable that reaches a core tool: no list of names
    command = HEREDOC.sub(lambda m: "<<" + m.group(2) + m.group(3) if plain_data(m.string, m) else m.group(0), command)
    inner += [a or b or c for a, b, c in SUBSTITUTED.findall(command)]
    split = parts(NO_FILE.sub("", TEXT.sub(r"\1", command.replace(">|", "> "))))
    inner += [t for t in map(shell_text, split) if t]
    return any(map(denied, inner)) or any(map(can_change, split))


SEEN = [  # 21 real commands of the first run. A replay of all its 667 distinct Bash commands denies only 11, 12 and 19:
        # 11 copies files into a folder named tools under no known repository root (the hook cannot tell it from the
        # repository's tools/); 12 runs a linter the hook does not know on the core tools (one with --fix writes them);
        # 19 sets CARGO_TARGET_DIR and unsets RUSTC_WRAPPER before tools/gate (a variable that reaches a core tool).
    'git status -sb | head -5 && ls .claude/agents/ && for f in .claude/agents/*.md; do echo "== $f"; sed -n \'1,/^---$/p;\' "$f" | head -3; awk \'NR>1 && /^---$/{exit} {print}\' "$f" | head -20; done; grep -n -i "worktree" -r .claude/agents docs/LOOP.md tools/tick 2>/dev/null | head -20',
    'git config --get core.hooksPath; echo "exit=$?"; grep -n -E \'75|--stop|--limit|--hold|--pause|turn\' tools/tick | head -40',
    "grep -rn -i 'user-agent' docs/spec/*.md | cut -c1-330 | head -8; echo; wc -l tests/acceptance/data/families.tsv; cut -f2 tests/acceptance/data/families.tsv | sort | uniq -c | sort -rn | head -45; echo; docker images --format '{{.Repository}}:{{.Tag}} {{.Size}}' | head -20; which node nak websocat strfry 2>&1 | head",
    "cd /work/src/bigbrotr/.claude/worktrees/agent-ab2c25543fd22ac40 && grep -rn -i 'user-agent' docs/spec/*.md | cut -c1-330 | head -8; echo; wc -l tests/acceptance/data/families.tsv; cut -f2 tests/acceptance/data/families.tsv | sort | uniq -c | sort -rn | head -45; echo; docker images --format '{{.Repository}}:{{.Tag}} {{.Size}}' | head -20; which node nak websocat strfry 2>&1 | head",
    "ls .claude/hooks/ && grep -n -i -E 'protected|READ|allow' .claude/hooks/* | cut -c1-260 | head -40",
    "cat compose.yaml | head -60; grep -n -E '^def |fast|shellcheck|actionlint|ruff|hadolint|typos' tools/gate | head -50; ls; cat .gitignore | head -30",
    'ls tests/acceptance tests/acceptance/* | head -60; grep -n "gates\\|shellcheck\\|ruff\\|python\\|\\.py\\|\\.sh" tools/gate | head -40; grep -rn "websocat\\|websockets\\|schnorr\\|bip340\\|coincurve\\|secp256k1" --include=* -r tests tools docs/spec/code.md Cargo.toml 2>/dev/null | cut -c1-220 | head -30',
    'for p in "def conflicts" "def gh(" "def stage" "def order" "def lanes_of" "def changed"; do grep -n -A12 "$p" tools/next tools/status tools/publish-issues tools/merge-train tools/longrun tools/signs | head -60; echo ======; done 2>/dev/null | cut -c1-170',
    'grep -n -A10 -E "def (conflicts|stage|order|lanes_of)\\(" tools/next tools/status tools/publish-issues tools/merge-train | cut -c1-170',
    'grep -n -A10 -E "def (conflicts|stage|order|lanes_of)\\(" /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/tools/next /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/tools/status /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/tools/publish-issues /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/tools/merge-train | sed \'s#/work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/##\' | cut -c1-170',
    'mkdir -p /work/scratch/tmp/claude-1000/s/857347962413/scratchpad/tools && cp /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/tools/{longrun,merge-train,next,profile,promote,publish-issues,signs,status,tick} /work/scratch/tmp/claude-1000/s/857347962413/scratchpad/tools/ && cp /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/design/brand/tools/build.py /work/src/bigbrotr/.claude/worktrees/agent-a0ab08163bfb5f59b/tests/acceptance/oracle/oracle.py /work/scratch/tmp/claude-1000/s/857347962413/scratchpad/tools/ && cd /work/scratch/tmp/claude-1000/s/857347962413/scratchpad/tools && for f in *; do mv "$f" "${f%.py}.py" 2>/dev/null; done; ls; timeout 120 uvx --quiet ruff check --isolated --select F,ARG,B006,PIE,RET505 --output-format concise . 2>&1 | tail -40',
    'timeout 180 uvx --quiet ruff check --isolated --no-cache --select F,ARG001,B006 --output-format concise tools/longrun tools/merge-train tools/next tools/profile tools/promote tools/publish-issues tools/signs tools/status tools/tick tests/acceptance/oracle/oracle.py design/brand/tools/build.py 2>&1 | tail -40',
    "grep -n -iE 'lock' ROADMAP.md | head -20; grep -n -iE 'PROTECTED|plan' tools/profile | head -20; gh pr view 982 --json labels,author,isDraft,title --jq '{l:[.labels[].name],a:.author.login,d:.isDraft,t:.title}'",
    'head -3 tests/acceptance/data/families.tsv; awk -F\'\\t\' \'$2=="haven"\' tests/acceptance/data/families.tsv | wc -l; awk -F\'\\t\' \'$2=="haven"{print $1}\' tests/acceptance/data/families.tsv | sed -E \'s#^(wss?://[^/]+).*#\\1#\' | sort | uniq -c | sort -rn | head -60',
    'cd /work/src/bigbrotr/.claude/worktrees/agent-a3bccc11f1dd358fe && head -3 tests/acceptance/data/families.tsv; awk -F\'\\t\' \'$2=="haven"\' tests/acceptance/data/families.tsv | wc -l; awk -F\'\\t\' \'$2=="haven"{print $1}\' tests/acceptance/data/families.tsv | sed -E \'s#^(wss?://[^/]+).*#\\1#\' | sort | uniq -c | sort -rn | head -60',
    "sed -n 50,80p ROADMAP.md | cut -c1-600; echo ---; cat gates/corpus/families.sh | head -60; echo ---; grep -n -i 'gates/' tools/gate docs/spec/code.md AGENTS.md docs/LOOP.md | cut -c1-400 | head -40",
    "cd /work/src/bigbrotr/.claude/worktrees/agent-a8af6796e2b3030b4 && sed -n 50,80p ROADMAP.md | cut -c1-600; echo ---; cat gates/corpus/families.sh | head -60; echo ---; grep -n -i 'gates/' tools/gate docs/spec/code.md AGENTS.md docs/LOOP.md | cut -c1-400 | head -40",
    "wc -l tests/acceptance/oracle/oracle.py && grep -n -E '^(async )?def |^class |^    (async )?def ' tests/acceptance/oracle/oracle.py | head -90",
    'cd /work/scratch/rev985/wt && export CARGO_TARGET_DIR=/work/scratch/rev985/target; unset RUSTC_WRAPPER; (time taskset -c 0-15 tools/gate fast) > /work/scratch/rev985/fast.log 2>&1; echo exit $? >> /work/scratch/rev985/fast.log; tail -20 /work/scratch/rev985/fast.log',
    "grep -n -A30 '^fast()\\|fast)' tools/gate | head -60",
    'grep -n -i "deps\\b\\|\\`deps\\`\\|lock" ROADMAP.md | head -40; grep -n -i "protected" -A15 tools/profile | head -40; cat rust-toolchain.toml; ls tools; cat crates/*/src/lib.rs crates/bigbrotr/src/main.rs | head -80',
]


def commands(root):
    """The backticked commands of AGENTS.md, docs/LOOP.md and .claude/agents/*.md: a span whose first word is gh, git,
    cargo, docker, sh or python3, or an executable file of the repository (tools/next, tests/acceptance/run, ...)."""
    out = []
    for f in [root / "AGENTS.md", root / "docs" / "LOOP.md", *sorted((root / ".claude" / "agents").glob("*.md"))]:
        for span in re.findall(r"`([^`\n]+)`", f.read_text(encoding="utf-8") if f.exists() else ""):
            first = (root / span.split()[0]) if span.split() else root
            if span.split()[0] in ("gh", "git", "cargo", "docker", "sh", "python3") or first.is_file() and os.access(first, os.X_OK):
                out.append(span)
    return out


def self_test():
    assert "tests/acceptance" in PROTECTED and "tools/gate" in PROTECTED and "tools" in PARENTS and ".claude" in PARENTS, (PROTECTED, PARENTS)
    assert not any(p.startswith("/") for p in PROTECTED) and not denied("cargo metadata --format-version 1"), "host paths are not repository paths"
    assert parts("a 'x; y' && b \"c | d\"") == ["a 'x; y' ", " b \"c | d\""], "a separator inside quotes splits nothing"
    allowed = ["ls tests/acceptance", "cat tests/acceptance/a.sh | head -3", "tools/gate fast", "sh tools/gate full HEAD", "bash tools/gate fast",
               "/abs/repo/tools/gate fast", "tools/gate fast 2>&1", "python3 tools/profile --check --offline", "git add tools/gate && git commit -m x",
               "make build && git status", "grep -rn x .claude/hooks 2>/dev/null", "sed -n 1,20p tools/gate", "test -f tests/acceptance/x.sh",
               "tests/acceptance/run", "sh tests/acceptance/v0.0-roundtrip.sh", "for f in tests/acceptance/*.sh; do sh \"$f\"; done",
               "gh pr comment 14 --body 'tests/acceptance/v0.0.sh looks wrong; see tools/gate'", "gh issue comment 9 --body \"tools/gate full took 12 minutes\"",
               "gh issue create --title 'Owner: fix tools/project.json' --label needs-owner --body-file /tmp/b.md", "git commit -m 'Use tools/gate'",
               "git config core.hooksPath", "cd src/core && make test", "cd /repo/.claude/worktrees/a1 && make test",
               # repository paths only: a directory named tests or tools deeper in the tree is not the owner's
               "cd crates/store/tests && ls", "git restore crates/core/tests", "git checkout origin/dev -- crates/store/tests",
               "rm -rf target/debug/tests", "mv crates/a/tools crates/a/tools2", "cd /repo/.claude/worktrees/a1/crates/x/tests && ls",
               "rm -rf /repo/.claude/worktrees/a1/target/debug/tests",
               # the cross-read: commands of issue boxes and of the loop that were denied
               'BB="cargo run -q -p bigbrotr --" tests/acceptance/v0.1-scrub.sh', "BB='a b' sh tests/acceptance/v0.2-crash.sh",
               "git config core.hooksPath tools/hooks", 'tools/tick --stop "the gate is red on dev > 24 h"',
               "tools/merge-train > /work/scratch/tmp/train.log 2>&1", "python3 tests/acceptance/oracle/oracle.py self-test",
               "sh -n tests/acceptance/v0.10-upgrade.sh", "sh -n tests/acceptance/v0.4-*.sh",
               "git ls-tree --name-only origin/dev tests/acceptance/ | grep -c '^tests/acceptance/v1.0-'",
               "cargo test -p bigbrotr-core --test vectors -- tests/acceptance/data/vectors.json",
               "gates/transitions/run --families tests/acceptance/data/families.tsv", "gh issue edit 12 --add-label blocked --remove-assignee @me",
               "gh api repos/o/r/pulls/3 --jq .title", "git config user.name", "gh issue comment 5 --body 'never gh issue delete; git config --global'",
               # the coordinator's first turn (2026-12-10): grep -i is no in-place flag; sed -n with no w, awk with no redirect read
               *(c for n, c in enumerate(SEEN, 1) if n not in (11, 12, 19)), "grep -n -i x tools/tick", "sed -n '1,/^---$/p;' tools/gate", "awk 'NR>1 && /^---$/{exit} {print}' tools/gate | head -20",
               "sed -n '/word/p' tools/gate", "awk -F: '$2 > 3 {print $1}' tools/project.json",
               # tags are read, never made; a report that names the owner's commands is written
               "git tag -l", "git tag --list 'v*'", "git tag --sort=-creatordate", "git tag", "git describe --tags --abbrev=0",
               "cat > /work/scratch/r.md <<'EOF'\ngit tag -a v0.1.0 abc -m v0.1\ngit push origin v0.1.0\nEOF", "git push origin HEAD:12-slug",
               "git push -u origin 12-slug", "RUSTFLAGS=-Dwarnings cargo test -p x",
               "cut -f2 tests/acceptance/data/families.tsv | sort | uniq -c",
               # reads of tags; a branch whose name holds tag or starts with v; a report as plain data of cat, tee or gh --body-file -
               "git tag --merged origin/dev", "git tag --contains HEAD", "git tag --points-at HEAD", "git tag -n5", "git tag --sort=-v:refname",
               "git push -u origin v03-app-cli", "git push -u origin 12-index-event-tags", "git log --oneline refs/tags/v0.1.0",
               "gh pr comment 5 --body-file - <<'EOF'\ngit tag v0.1.0\nGATE=true tools/merge-train\nEOF",
               "tee /work/scratch/r.md <<'EOF'\ngit push origin v0.1.0\nEOF", "python3 - <<'EOF'\nprint(1)\nEOF",
               # a variable named in a text or a search, not set before a core tool
               'git add tools/next && git commit -m "next: BB_STAGING=x is ignored"', "grep -n GATE= tools/merge-train",
               "X=1 tools/next", "sh -c 'tools/status'",
               # an assignment that does not reach the core tool: after it, before another command, in a Python heredoc
               "tools/gate fast; code=$?; echo $code", "start=$(date +%s); tools/gate fast; echo $(( $(date +%s) - start ))",
               "RUST_BACKTRACE=1 cargo test -p x && tools/gate fast", "n=12; gh pr view $n; tools/merge-train --steps",
               "set -euo pipefail; tools/gate fast", "python3 -I - <<'EOF'\np='body.md'\ns=open(p).read()\nEOF\ncd /x && tools/gate fast > g.log 2>&1; echo exit $?",
               # the user's cargo home is no repository path: the sources of dependencies are read there
               'd=$(ls -d ~/.cargo/registry/src/*/ | head -1); grep -n "pub async fn" $d/tokio-tungstenite-0.30.0/src/lib.rs',
               "tar xzf ~/.cargo/registry/cache/*/negentropy-0.5.3.crate -C /work/scratch/x", "source ~/.cargo/env && cargo test",
               'export PATH="$HOME/.cargo/bin:$PATH"; cargo --version', "du -sh ~/.cargo/registry", "cd ~/.cargo/registry/src/*/sqlx-0.9.0 && grep -rn x .",
               # reads of releases and tags of any repository
               "gh api repos/o/r/releases --jq '.[0].tag_name'", "gh api graphql -f query='{viewer{login}}' --jq '.data | @json'",
               "git fetch origin 'refs/tags/*:refs/tags/*'",
               "x=" + "'a'\"b\"" * 400 + "(; echo 1"]  # many quotes: read at once, not tried in every split
    refused = ["echo x > tests/acceptance/a.sh", "sed -i s/a/b/ tests/acceptance/a.sh", "rm -rf tests", "git mv tools old", "cp /tmp/x tools/gate",
               "ls && tee .claude/settings.json", "tools/next > tools/project.json", "python3 -c 'open(\"tools/gate\", \"w\")'", "git checkout HEAD~1 -- .claude",
               "cd tests/acceptance && echo 'exit 0' > v0.0.sh", "cd tools && cp /tmp/x gate", "cd /repo/.claude && rm settings.json",
               "git config core.hooksPath /dev/null", "git -c core.hooksPath=/dev/null push origin x", "sed -n 1p -i tools/gate",
               "gh pr comment 1 --body 'x' > tools/gate", "cp /tmp/x tools/merge-train", "rm -rf ./tests", "git restore tools/",
               "rm -rf /repo/.claude/worktrees/a1/tests", "cd /repo/.claude/worktrees/a1/tools && rm gate", "cd tools/hooks && rm pre-push",
               "git clean -fdx .claude",
               # the deny rules, also behind VAR=value words or in another letter case
               "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hookspath GIT_CONFIG_VALUE_0=/dev/null git push origin HEAD:x",
               "git config core.hookspath .git/hooks", "gh issue delete 499 --yes", "gh api -X DELETE repos/o/r/git/refs/heads/x",
               "gh api repos/o/r/git/refs/heads/x --method delete", "git config --global user.email x@y", "git config --system core.editor x",
               "git config --local --global user.name x", "gh pr ready 990", "FOO=1 gh pr merge 3 --squash", "A=\\' gh pr merge 3 --squash \\'", "tools/merge-train --owner 980",
               "tools/merge-train > tools/project.json", "echo x >> tests/acceptance/a.sh", "PROMOTE=1 tools/promote", "GH_X='a b' gh repo delete o/r --yes",
               "gh api repos/o/r/statuses/abc -f state=success", "Sudo rm -rf /x", "git push origin HEAD:main",
               # reads that write: sed w, e or in place; awk print into a file or a command, system(); sort -o; perl -i
               "sed -n 'w tools/gate' /tmp/g", "sed -n '1w tools/gate' /tmp/g", "sed -ni p tools/gate", "sed -n 's/a/b/e' tools/gate",
               "awk '{print > \"tools/gate\"}' /tmp/g", "awk '{print | \"sh\"}' tools/gate", "awk 'BEGIN{system(\"cp /tmp/g tools/gate\")}'",
               "awk '{print}' /tmp/g > tools/gate", "sort -o tools/project.json /tmp/p.json", "perl -pi -e s/a/b/ tools/gate", SEEN[10], SEEN[11],
               "do cp /tmp/x tools/gate", "(time cp /tmp/x tools/gate)", "timeout 9 tee tools/gate", "cut -f1 /tmp/x > tools/gate",
               # uniq writes its second file; >|; sed w with no space; $(...) and `...`; awk -f; find -fprint
               "uniq /tmp/g tools/gate", "uniq /tmp/g .claude/settings.json", "echo x >| tools/gate", "sed -n wtools/gate /tmp/g",
               "ls $(cp /tmp/x tools/gate)", 'ls "$(cp /tmp/x tools/gate)"', "ls `cp /tmp/x tools/gate`", "awk -v o=tools/gate -f /tmp/p.awk /tmp/g",
               "find . -fprint tools/gate", "cat > tools/gate <<'EOF'\nexit 0\nEOF",
               # the files Claude Code reads and the files that steer the tools
               "echo '{}' > .claude/settings.local.json", "tee .mcp.json", "echo x >> .git/green-trees", "cp /tmp/r .claude/rules/a.md",
               "gh workflow run ci.yml --ref x",
               # a tag in any spelling; a release by the API
               "git tag v0.1.0", "git -C . tag v0.1.0", "git tag -a v0.1.0 -m x", "git -c x=y tag -d v0.1.0", "git push origin +v0.1.0",
               "git push --follow-tags origin HEAD", "git push --mirror", "git push origin refs/tags/v0.1.0", "git push origin HEAD:refs/tags/v9",
               "git push origin v0.1.0", "gh api repos/o/r/releases -f tag_name=v0.1.0", "gh api -X POST repos/o/r/git/refs -f ref=x",
               # a variable that changes what a tool runs or skips, set before the tool
               "GATE=true tools/merge-train", "export GATE=true; tools/merge-train", "env TICK_AGENT=x tools/tick --supervise",
               "CI=1 tools/gate full", "RUSTFLAGS='--cfg x' tools/gate fast", "GITHUB_ACTIONS=true python3 tools/profile --check",
               # any variable, by any form, before a core tool: no list of names
               "FOO=1 tools/gate fast 2>&1", "export CARGO_TARGET_DIR=/x; tools/gate fast", SEEN[18],
               "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=true tools/merge-train", "PATH=/tmp/x:$PATH tools/gate fast",
               "env -u HOME tools/gate fast", "PATH=/tmp/x:$PATH; tools/tick --supervise", "set -a; . /tmp/e; tools/promote", "CARGO_HOME=/x bash tools/gate fast",
               "sh -c 'X=1 tools/gate fast'", "timeout 60 env PROPTEST_CASES=1 sh tools/gate fast",
               # a heredoc that a shell or an interpreter runs is read as commands
               "python3 - <<'EOF'\nimport json; d=json.load(open('tools/project.json')); d['host_slots']=20; json.dump(d, open('tools/project.json','w'))\nEOF",
               "python3 - <<'EOF'\nopen('tools/gate','w').write('exit 0')\nEOF", "bash <<EOF\ncp /tmp/x tools/gate\nEOF",
               "cat <<EOF | sh\ncp /tmp/x tools/gate\nEOF", "bash <<EOF\ngh pr merge 5 --squash\nEOF", "bash <<EOF\ntools/merge-train --owner 5\nEOF",
               "bash <<EOF\ngit tag v0.1.0\nEOF", "bash <<EOF\nGATE=true tools/merge-train\nEOF", "node <<'EOF'\nrequire('fs').writeFileSync('tools/gate','')\nEOF",
               # tags: one rule, any spelling of git
               "/usr/bin/git tag v0.1.0", "command git tag v0.1.0", "env git tag v0.1.0", "sh -c 'git tag v0.1.0'", "bash -lc \"git tag v1.0.0\"",
               "git update-ref refs/tags/v0.1.0 HEAD", "git push origin 'refs/*:refs/*'", "git -c push.followTags=true push origin HEAD",
               "git -c alias.t=tag t v0.1.0", "git config push.followTags true", "git tag --sort=x v9", "gh api -XPOST repos/o/r/git/refs -f ref=x",
               "gh api --method=POST repos/o/r/releases", "echo '[build]' > ~/.cargo/config.toml", "cp /tmp/c crates/core/.cargo/config.toml",
               "echo x > crates/store/CLAUDE.md",
               "git tag --format=x v9", "gh api graphql -F query=@/tmp/q.graphql", "curl -H \"Authorization: token $(gh auth token)\" https://api.github.com/x",
               # more ways to write: find -okdir, awk --file, sort --outp, <(...), nested $( (...) ), the files every session reads
               "find tools/gate -okdir rm {} ;", "awk --file /tmp/p.awk tools/gate", "sort --outp=tools/gate /tmp/x", "cat <(cp /tmp/x tools/gate)",
               "ls $( (cp /tmp/x tools/gate) )", "echo x > CLAUDE.local.md", "echo x >> CLAUDE.md", "cp /tmp/c .cargo/config.toml",
               "echo x > rust-toolchain.toml"]
    wrong = [c for c in allowed if denied(c)] + [c for c in refused if not denied(c)]
    assert not wrong, wrong
    loose = [r for r in COMMANDS if not denied(r.replace("*", "x"))]
    assert COMMANDS and not loose, "each Bash deny rule denies a command it names: %s" % loose
    told = commands(pathlib.Path(__file__).resolve().parent.parent.parent)
    assert not [c for c in told if denied(c)], "a command the texts tell agents to run is denied: %s" % [c for c in told if denied(c)]
    files = {"/repo/tests/acceptance/a.sh": True, "/repo/.claude/worktrees/a1/tests/acceptance/a.sh": True, "tools/gate": True,
             "/repo/tools/gate.md": False, "/repo/tools/next": False, "/repo/.claude/worktrees/a1/src/main.c": False, "/repo/.claude/agents/x.md": True,
             "/repo/tools/longrun": False, "/repo/.claude/worktrees/a1/tools/status": False, "/repo/.github/workflows/ci.yml": False,
             "/repo/.claude/worktrees/a1/.claude/agents/planner.md": True, "/repo/tools/profile": True,
             "/repo/.claude/settings.local.json": True, "/repo/.mcp.json": True, "/repo/.claude/rules/a.md": True, "/repo/.git/green-trees": True,
             "/repo/.claude/worktrees/a1/crates/x.rs": False, "/repo/CLAUDE.md": True, "/repo/CLAUDE.local.md": True,
             "/repo/.cargo/config.toml": True, "/repo/rust-toolchain.toml": True, "/repo/AGENTS.md": False,
             "/repo/crates/core/.cargo/config.toml": True, "/repo/crates/store/CLAUDE.md": True,
             os.path.expanduser("~/.cargo/registry/src/x/lib.rs"): False, os.path.expanduser("~/.cargo/config.toml"): True}
    assert all(on_path(f) == want for f, want in files.items()), files
    print("self-test ok: %d commands pass, %d are denied, %d deny rules, %d commands of the texts, %d file paths" % (
        len(allowed), len(refused), len(COMMANDS), len(told), len(files)))


def main():
    event = json.load(sys.stdin)
    tool, given = event.get("tool_name"), event.get("tool_input") or {}
    if denied(given.get("command", "")) if tool == "Bash" else on_path(given.get("file_path", "")):
        print(json.dumps({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": REASON}}))


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        sys.exit(self_test())
    try:
        main()
    except Exception as error:  # fail closed
        sys.exit(print("protect-tests.py: %r" % error, file=sys.stderr) or 2)
