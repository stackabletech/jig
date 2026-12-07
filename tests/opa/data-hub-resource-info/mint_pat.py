#!/usr/bin/env python
# Prints a DataHub Personal Access Token for the bootstrap user `datahub`, minted through the
# frontend's GraphQL API, and nothing else on stdout. Fails while GMS has not yet bootstrapped the
# policies that let that user mint one, which is after the frontend reports available.
import sys

import requests

FRONTEND = "http://datahub-datahub-frontend:9002"
MUTATION = """
mutation {
  createAccessToken(input: {
    type: PERSONAL, actorUrn: "urn:li:corpuser:datahub", duration: ONE_DAY, name: "resource-info-fetcher"
  }) { accessToken }
}
"""

session = requests.Session()
response = session.post(
    f"{FRONTEND}/logIn", json={"username": "datahub", "password": "datahub"}, timeout=10
)
assert response.ok, f"logIn: HTTP {response.status_code}: {response.text}"
response = session.post(
    f"{FRONTEND}/api/v2/graphql", json={"query": MUTATION}, timeout=30
)
assert response.ok, f"createAccessToken: HTTP {response.status_code}: {response.text}"
token = ((response.json().get("data") or {}).get("createAccessToken") or {}).get(
    "accessToken"
)
assert token, f"createAccessToken: no token in {response.text}"
sys.stdout.write(token)
