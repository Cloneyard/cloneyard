CREATE INDEX session_clone ON session (clone_id);

CREATE INDEX api_request_session ON api_request (session_id);
