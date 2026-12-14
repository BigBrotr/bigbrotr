Title: Later: the documents that the held-out scripts of v0.3 read get their committed schema at v0.3
Labels: later
Milestone: v0.3

The scripts read `backup.run`, `backup.list`, `restore`, `sql` and `init`, so `docs/spec/api.md#documents` settles them at v0.3, but no v0.3 issue commits their schema; #823 does it at v0.7. Source: plan PR #1204; trigger: the next plan run that reads v0.3, which gives each one an issue and each `store-ops` file its lane path.
