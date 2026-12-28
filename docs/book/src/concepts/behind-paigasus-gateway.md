# Run a Helikon agent behind the Paigasus gateway

The Paigasus gateway can stand between your clients and your agent. The client authenticates to the gateway. The gateway decides if the client can call the agent, and then calls the agent with a bearer value that only the gateway and the agent know. This page shows the agent side.

> **Status.** The gateway calls an agent over [AG-UI](https://docs.ag-ui.com/). The server on this page serves the Helikon runs routes, not AG-UI. So you can protect and probe this server today, and you can call it directly, but the gateway cannot run it. The AG-UI server of Helikon is in `paigasus-helikon-runtime-agentcore`; see [Runtimes](./runtimes.md). It does not use the bearer layer yet.

## What the agent must do

- **Check the bearer value.** The gateway sends `Authorization: Bearer <value>`. The agent refuses each other request.
- **Answer a health probe with no credential.** The probe of the gateway is a GET without the bearer value.
- **Expect no caller identity.** The gateway sends no user, no organization and no key id. The agent cannot tell two callers apart. Do not use a header as an identity.

`BearerAuth` and `GET /healthz` do the first two parts. `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix` have them with the same names and the same answers.

## A complete server

```rust,ignore
{{#include ../../../../crates/paigasus-helikon-runtime-axum/examples/bearer_server.rs:22:}}
```

This is the example `bearer_server` of `paigasus-helikon-runtime-axum`. It listens on the loopback address. In a container, listen on `0.0.0.0:8080`.

## Make the bearer value

Use a long random value, and use a different value for each agent:

```sh
AGENT_BEARER="$(openssl rand -hex 32)"
export AGENT_BEARER
cargo run -p paigasus-helikon-runtime-axum --example bearer_server
```

In a deployment, mount the value as a file and set `AGENT_BEARER_FILE` to its path. A newline at the end of the file is permitted. The file holds the value alone, without the word `Bearer`.

If the file is missing, or if the value is empty, the program stops with an error. The server does not start without protection. The server reads the value one time, so restart it after a change.

## Check the server

```sh
curl http://localhost:8080/healthz
# {"status":"ok"}

curl -i http://localhost:8080/agents
# HTTP/1.1 401 Unauthorized

curl -H "Authorization: Bearer $AGENT_BEARER" http://localhost:8080/agents
# [{"name":"echo","description":"Echoes the caller's input back as an assistant message."}]
```

The body of `/healthz` is always the same. It names no agent and no version.

Use TLS between the gateway and the agent. The bearer value is readable on a connection without TLS.

## Register the agent

You register an agent in Paigasus, not in Helikon. The registration of external agents is not in a Paigasus release yet, so this page gives the values and no command:

| Value | What to give |
| --- | --- |
| Label | The name in the gateway path `/agents/{label}`: 1 to 64 characters from `A-Z`, `a-z`, `0-9`, `_` and `-`. It cannot change later |
| URL | The full URL of the AG-UI endpoint, with no query, fragment or user info. The gateway sends its POST to exactly this URL |
| Protocol | AG-UI |
| Health path | `/healthz` |
| Credential | The bearer value. Paigasus seals it and does not show it again |

A change of the URL removes the credential, so give the credential again with the new URL.

## Sessions

The bearer layer inserts no `Principal`, because all requests come from one caller: the gateway. A direct request to the runs routes with `X-Session-Id` thus gets `403 Forbidden`. If one shared session namespace is correct for your deployment, call `.allow_unbound_sessions()` on the builder. See [Session affinity](./axum-server.md#session-affinity).
