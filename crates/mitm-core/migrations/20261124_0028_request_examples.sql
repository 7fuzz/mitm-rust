CREATE TABLE IF NOT EXISTS request_examples (
    id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description TEXT,
    method TEXT NOT NULL,
    url TEXT NOT NULL,
    request_headers_json TEXT NOT NULL DEFAULT '[]',
    request_body TEXT,
    status_code INTEGER NOT NULL,
    response_headers_json TEXT NOT NULL DEFAULT '[]',
    response_body TEXT,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_request_examples_request ON request_examples(request_id, created_at_ms);
