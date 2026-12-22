-- The rows of relay_list after the URL rules (docs/spec/statistics.md#relay-list).
INSERT INTO relay_list_next
SELECT unhex(author), url, marker FROM input('author String, url String, marker String')
