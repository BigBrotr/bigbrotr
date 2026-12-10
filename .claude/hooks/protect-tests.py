#!/usr/bin/env python3
"""PreToolUse hook for Bash, Edit and Write: deny a call that can change a protected path.

The protected paths are the Edit(...) deny rules of .claude/settings.json: that list is their only home. A rule on
an absolute path (Edit(//...): a host path outside the repository) is left to Claude Code and the file system.
Edit and Write: denied when the file is on a protected path, at any depth (a worktree too).
Bash: a command part that names a protected path passes only when it is a known read-only command, the
run of a script in tools/, of a held-out check or of a project program (cargo test or run, gates/, the built
binary), and redirects no output into a protected path; a quoted text with no protected path is not looked at.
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
Input: the hook JSON on stdin. Output: a deny decision as JSON, or nothing. An error blocks the call (exit 2).
This is not a sandbox: a command that reaches the path without naming it passes.
Test: .claude/hooks/protect-tests.py --self-test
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
                       r"|(ls|cat|head|tail|wc|grep|rg|find|test|\[|diff|cmp|jq|stat|sort|for|sed -n|awk|git (diff|log|show|status|add|commit|blame|ls-files|ls-tree))\b)")
WRITES = re.compile(r"--output|-delete|-exec|-ok\b|--in-place|^(sed|perl)\b.*\s-[a-zA-Z]*i|^sort\b.*\s-[a-zA-Z]*o")  # -i: in place
PROGRAM = {"sed": re.compile(r"(^|[;{}\s\d$/!'\"])[wWe]\b"),            # a sed script that writes a file or runs one
           "awk": re.compile(r"\bprintf?\b[^;}]*[>|]|\bsystem\s*\(")}  # an awk program that prints into a file or a command
REDIRECT = re.compile(r">+\s*(\S+)")  # its target: a write only into a protected path counts
QUOTED = re.compile(r"'[^']*'|\"(\\.|[^\"\\])*\"")  # a quoted text
WHOLE_DIR = re.compile(r"^(rm|mv|git (rm|mv|checkout|restore|clean))\b")  # then a parent directory as one of its words
HOOKS_PATH = re.compile(r"core\.hooksPath(=|\s+)(?!['\"]?tools/hooks/?['\"]?(\s|$))\S|--unset\S*\s+core\.hooksPath", re.I)
TEXT = re.compile(r"""(--body|--title|--message|--notes|--comment|-[mbt])[ =]('[^']*'|"(\\.|[^"\\])*")""")  # a text argument
NO_FILE = re.compile(r"\d?>&\d|[012&]?>\s*/dev/null")  # redirects that write no file
ENV = re.compile(r"""^\s*(\w+=('[^']*'|"[^"]*"|\S)*\s+)*""")  # leading VAR=value words, a value quoted or not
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
    return any(("/" + path).endswith("/" + p) or "/%s/" % p in "/" + path for p in PROTECTED)


def rule_hit(part):  # a Bash(...) deny rule of the settings matches the part, with or without its VAR=value words
    texts = {part.strip().lower(), ENV.sub("", part).strip().lower()}
    return any(fnmatch.fnmatchcase(t, rule.lower()) for t in texts for rule in COMMANDS)


def can_change(part):
    if HOOKS_PATH.search(part) or rule_hit(part):
        return True
    part = ENV.sub("", part)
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


def denied(command):
    return any(map(can_change, parts(NO_FILE.sub("", TEXT.sub(r"\1", command)))))


COORDINATOR = ("git status -sb | head -5 && ls .claude/agents/ && for f in .claude/agents/*.md; do echo \"== $f\"; sed -n '1,/^---$/p;' \"$f\" "
               "| head -3; awk 'NR>1 && /^---$/{exit} {print}' \"$f\" | head -20; done; grep -n -i \"worktree\" -r .claude/agents docs/LOOP.md "
               "tools/tick 2>/dev/null | head -20")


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
               "/abs/repo/tools/gate fast", "FOO=1 tools/gate fast 2>&1", "python3 tools/profile --check --offline", "git add tools/gate && git commit -m x",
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
               "sh -n tests/acceptance/v0.8-upgrade.sh", "sh -n tests/acceptance/v0.4-*.sh",
               "git ls-tree --name-only origin/dev tests/acceptance/ | grep -c '^tests/acceptance/v1.0-'",
               "cargo test -p bigbrotr-core --test vectors -- tests/acceptance/data/vectors.json",
               "gates/transitions/run --families tests/acceptance/data/families.tsv", "gh issue edit 12 --add-label blocked --remove-assignee @me",
               "gh api repos/o/r/pulls/3 --jq .title", "git config user.name", "gh issue comment 5 --body 'never gh issue delete; git config --global'",
               # the coordinator's first turn (2026-12-10): grep -i is no in-place flag; sed -n with no w, awk with no redirect read
               COORDINATOR, "grep -n -i x tools/tick", "sed -n '1,/^---$/p;' tools/gate", "awk 'NR>1 && /^---$/{exit} {print}' tools/gate | head -20",
               "sed -n '/word/p' tools/gate", "awk -F: '$2 > 3 {print $1}' tools/project.json"]
    refused = ["echo x > tests/acceptance/a.sh", "sed -i s/a/b/ tests/acceptance/a.sh", "rm -rf tests", "git mv tools old", "cp /tmp/x tools/gate",
               "ls && tee .claude/settings.json", "tools/next > tools/project.json", "python3 -c 'open(\"tools/gate\", \"w\")'", "git checkout HEAD~1 -- .claude",
               "cd tests/acceptance && echo 'exit 0' > v0.0.sh", "cd tools && cp /tmp/x gate", "cd /repo/.claude && rm settings.json",
               "git config core.hooksPath /dev/null", "git -c core.hooksPath=/dev/null push origin x", "sed -n 1p -i tools/gate",
               "gh pr comment 1 --body 'x' > tools/gate", "cp /tmp/x tools/merge-train", "rm -rf ./tests", "git restore tools/",
               "rm -rf /repo/.claude/worktrees/a1/tests", "cd /repo/.claude/worktrees/a1/tools && rm gate", "cd tools/hooks && rm pre-push",
               "git clean -fdx .claude",
               # X7 of the lead: the deny rules, also behind VAR=value words or in another letter case
               "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hookspath GIT_CONFIG_VALUE_0=/dev/null git push origin HEAD:x",
               "git config core.hookspath .git/hooks", "gh issue delete 499 --yes", "gh api -X DELETE repos/o/r/git/refs/heads/x",
               "gh api repos/o/r/git/refs/heads/x --method delete", "git config --global user.email x@y", "git config --system core.editor x",
               "git config --local --global user.name x", "gh pr ready 990", "FOO=1 gh pr merge 3 --squash", "tools/merge-train --owner 980",
               "tools/merge-train > tools/project.json", "echo x >> tests/acceptance/a.sh", "PROMOTE=1 tools/promote", "GH_X='a b' gh repo delete o/r --yes",
               "gh api repos/o/r/statuses/abc -f state=success", "Sudo rm -rf /x", "git push origin HEAD:main",
               # reads that write: sed w, e or in place; awk print into a file or a command, system(); sort -o; perl -i
               "sed -n 'w tools/gate' /tmp/g", "sed -n '1w tools/gate' /tmp/g", "sed -ni p tools/gate", "sed -n 's/a/b/e' tools/gate",
               "awk '{print > \"tools/gate\"}' /tmp/g", "awk '{print | \"sh\"}' tools/gate", "awk 'BEGIN{system(\"cp /tmp/g tools/gate\")}'",
               "awk '{print}' /tmp/g > tools/gate", "sort -o tools/project.json /tmp/p.json", "perl -pi -e s/a/b/ tools/gate"]
    wrong = [c for c in allowed if denied(c)] + [c for c in refused if not denied(c)]
    assert not wrong, wrong
    loose = [r for r in COMMANDS if not denied(r.replace("*", "x"))]
    assert COMMANDS and not loose, "each Bash deny rule denies a command it names: %s" % loose
    told = commands(pathlib.Path(__file__).resolve().parent.parent.parent)
    assert not [c for c in told if denied(c)], "a command the texts tell agents to run is denied: %s" % [c for c in told if denied(c)]
    files = {"/repo/tests/acceptance/a.sh": True, "/repo/.claude/worktrees/a1/tests/acceptance/a.sh": True, "tools/gate": True,
             "/repo/tools/gate.md": False, "/repo/tools/next": False, "/repo/.claude/worktrees/a1/src/main.c": False, "/repo/.claude/agents/x.md": False}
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
