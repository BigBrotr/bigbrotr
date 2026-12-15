Title: Later: with auth = "on" history stops below a refused_auth window only after the session with access = auth was refused too
Labels: later
Milestone: v0.5

`docs/spec/collect.md#history-asks`: at v0.2 every `refused_auth` history session since the last probe stops history at its window. With `auth = "on"` only a refused session with `access = auth` does. Source: plan restructure of #555, round 4; trigger: the first plan run of v0.5 (#756 has no box for it).
