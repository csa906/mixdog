-- Usage ledger v6 delta: applied to a v5 ledger inside the BEGIN IMMEDIATE transaction that sets user_version.
--
-- The reasoning effort a request was sent with is the request's own fact, as its first-output time is: one row per
-- record whose send carried an effort. Inside the route signature it would split every route, and its day sums, by
-- effort. A record written before this version, or sent without an effort, has no row.

CREATE TABLE usage_request_effort (
        id BLOB PRIMARY KEY, effort TEXT NOT NULL
    ) WITHOUT ROWID;

PRAGMA user_version = 6;
