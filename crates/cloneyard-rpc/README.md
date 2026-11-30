# cloneyard-rpc

JSON-RPC 2.0 with one message per line (NDJSON), over any byte stream: the daemon's Unix socket now, a plugin's stdio later.

## Scope

- The message types and the standard error codes.
- `Router`: method names mapped to async handlers with typed params and results; `Router::handle::<M>` takes a method from `cloneyard-api`, so the handler can't drift from its types, and sends a `HandlerError::Method` with its code and its fields as data.
- `Router::upgrade::<M>`: a method whose handler also returns an `Upgrade`, which takes the connection over as a raw stream once the response is out, with whatever the client sent after its request; a method that fails leaves the connection serving.
- `serve`: answers requests on a reader and writer pair until the reader ends or a method takes the connection over.
- `Client`: calls methods one at a time over the same kind of pair; `Client::request::<M>` takes a method from `cloneyard-api` and gives back its own errors as `ClientError::Method`, and `Client::into_parts` gives back the reader, with what it buffered, and the writer, for a connection that a method took over.

## Out of scope

- Transports: the caller opens the socket, pipe or WebSocket and passes its two halves in.
- Method names and their params and results, which live in `cloneyard-api`.
- Batches, which get -32600 until something needs them.

[ADR 0002](../../docs/adr/0002-json-rpc-over-ndjson.md) explains NDJSON and the own dispatcher.
