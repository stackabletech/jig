#!/usr/bin/env python
# Runs in an Airflow container and asks Airflow's own OpenLineage client how it sends events, which
# is what the operator's environment variables configure.
#
# Usage: ol_transport.py <url> <token or "none">
#
# With TLS, `verify` has to stay on: the events then arrive only if the client trusts the receiver's
# CA, where `verify: false` would deliver them over TLS that nobody checked.
import sys

from airflow.providers.openlineage.plugins.adapter import OpenLineageAdapter

url, token = sys.argv[1:3]

transport = OpenLineageAdapter().get_or_create_openlineage_client().transport
assert type(transport).__name__ == "HttpTransport", (
    f"The client sends through {type(transport).__name__}"
)
assert transport.url == url, f"The client sends to {transport.url}, expected {url}"
assert transport.config.verify is True, (
    f"The client's `verify` is {transport.config.verify!r}, expected True"
)
auth = transport.config.auth
if token == "none":
    assert type(auth).__name__ == "TokenProvider", (
        f"The client authenticates with {type(auth).__name__}"
    )
else:
    assert type(auth).__name__ == "ApiKeyTokenProvider" and auth.api_key == token, (
        f"The client authenticates with {type(auth).__name__}, expected the API key {token}"
    )
print(
    f"The client sends to {url}, verifies the server and authenticates with {type(auth).__name__}"
)
