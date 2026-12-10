#!/usr/bin/env python3
"""PreToolUse hook for Bash, Edit and Write: deny a call that can change a protected path.

The protected paths are the Edit(...) deny rules of .claude/settings.json: that list is their only home. A rule on
an absolute path (Edit(//...): a host path outside the repository) is left to Claude Code and the file system.
Edit and Write: denied when the file is on a protected path, at any depth (a worktree too).
Bash: a command part that names a protected path passes only when it is a known read-only command, the
run of a script in tools/ or of a held-out check, and writes no file. Also denied: rm, mv or a git restore
of a parent directory, cd into one or into a protected path, and a change of core.hooksPath. A parent
directory (tests, tools, .claude, ...) counts only as a repository path: relative to the repository root
(the commands run there), or absolute under a repository root (CLAUDE_PROJECT_DIR, a .claude/worktrees/<name>
worktree, a directory with .git); crates/store/tests or target/debug/tests is not tests. An absolute path
under no known root keeps the suffix match. Text after --body, --title or -m is
not looked at; a report that names a protected path goes through --body-file.
Input: the hook JSON on stdin. Output: a deny decision as JSON, or nothing. An error blocks the call (exit 2).
This is not a sandbox: a command that reaches the path without naming it passes.
Test: .claude/hooks/protect-tests.py --self-test
"""
import json
import os
import pathlib
import re
import shlex
import sys

RULES = json.loads((pathlib.Path(__file__).resolve().parent.parent / "settings.json").read_text(encoding="utf-8"))["permissions"]["deny"]
PROTECTED = [re.sub(r"^\**/|/\*\*$", "", r[5:-1]) for r in RULES if r.startswith("Edit(") and not r.startswith("Edit(//")]
PARENTS = sorted({"/".join(p.split("/")[:n]) for p in PROTECTED for n in range(1, len(p.split("/")))})
READ_ONLY = re.compile(r"((sh |bash |python3 )?(\S*/)?tools/[\w-]+( |$)|(sh |bash )?(\S*/)?tests/acceptance/[\w./-]+( |$)"
                       r"|(ls|cat|head|tail|wc|grep|rg|find|test|\[|diff|cmp|jq|stat|sort|for|sed -n|git (diff|log|show|status|add|commit|blame|ls-files))\b)")
WRITES = re.compile(r">|--output|-delete|-exec|-ok\b|\s-i\b|--in-place")
WHOLE_DIR = re.compile(r"^(rm|mv|git (rm|mv|checkout|restore|clean))\b")  # then a parent directory as one of its words
HOOKS_PATH = re.compile(r"core\.hooksPath(=|\s+\S)|--unset\S*\s+core\.hooksPath")
TEXT = re.compile(r"""(--body|--title|--message|--notes|--comment|-[mbt])[ =]('[^']*'|"(\\.|[^"\\])*")""")  # a text argument
NO_FILE = re.compile(r"\d?>&\d|[012&]?>\s*/dev/null")  # redirects that write no file
ENV = re.compile(r"^\s*(\w+=\S*\s+)*")                  # leading VAR=value words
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


def can_change(part):
    part = ENV.sub("", part)
    cd = re.match(r"cd\s+[\"']?([^\s\"']+)", part)
    if cd and names(cd.group(1), PARENTS, inside=False) or cd and names(cd.group(1), PROTECTED):
        return True
    if WHOLE_DIR.match(part.strip()) and any(names(w, PARENTS, inside=False) for w in words(part)[1:] if not w.startswith("-")):
        return True
    if HOOKS_PATH.search(part):
        return True
    if not any(path in part for path in PROTECTED):
        return False
    return bool(WRITES.search(part)) or not READ_ONLY.match(part)


def denied(command):
    return any(map(can_change, re.split(r"&&|\|\||[;|&\n]", NO_FILE.sub("", TEXT.sub(r"\1", command)))))


def self_test():
    assert "tests/acceptance" in PROTECTED and "tools/gate" in PROTECTED and "tools" in PARENTS and ".claude" in PARENTS, (PROTECTED, PARENTS)
    assert not any(p.startswith("/") for p in PROTECTED) and not denied("cargo metadata --format-version 1"), "host paths are not repository paths"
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
               "rm -rf /repo/.claude/worktrees/a1/target/debug/tests"]
    refused = ["echo x > tests/acceptance/a.sh", "sed -i s/a/b/ tests/acceptance/a.sh", "rm -rf tests", "git mv tools old", "cp /tmp/x tools/gate",
               "ls && tee .claude/settings.json", "tools/next > tools/project.json", "python3 -c 'open(\"tools/gate\", \"w\")'", "git checkout HEAD~1 -- .claude",
               "cd tests/acceptance && echo 'exit 0' > v0.0.sh", "cd tools && cp /tmp/x gate", "cd /repo/.claude && rm settings.json",
               "git config core.hooksPath /dev/null", "git -c core.hooksPath=/dev/null push origin x", "sed -n 1p -i tools/gate",
               "gh pr comment 1 --body 'x' > tools/gate", "cp /tmp/x tools/merge-train", "rm -rf ./tests", "git restore tools/",
               "rm -rf /repo/.claude/worktrees/a1/tests", "cd /repo/.claude/worktrees/a1/tools && rm gate", "cd tools/hooks && rm pre-push",
               "git clean -fdx .claude"]
    wrong = [c for c in allowed if denied(c)] + [c for c in refused if not denied(c)]
    assert not wrong, wrong
    files = {"/repo/tests/acceptance/a.sh": True, "/repo/.claude/worktrees/a1/tests/acceptance/a.sh": True, "tools/gate": True,
             "/repo/tools/gate.md": False, "/repo/tools/next": False, "/repo/.claude/worktrees/a1/src/main.c": False, "/repo/.claude/agents/x.md": False}
    assert all(on_path(f) == want for f, want in files.items()), files
    print("self-test ok: %d commands pass, %d are denied, %d file paths" % (len(allowed), len(refused), len(files)))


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
