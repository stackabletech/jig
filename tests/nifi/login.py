#!/usr/bin/env python
# Ask NiFi for an access token and check the answer against the expected one.
#
#   login.py <base url> <user> <password> accepted|refused
#
# "refused" passes only on the answer NiFi gives for bad credentials. Any other failure, such as a
# node that is not serving yet, fails the check either way, so a NiFi that is down cannot pass as
# one that refused the login.
import sys

import requests
import urllib3

REFUSED_STATUS = 400
REFUSED_BODY = "The supplied username and password are not valid."

base_url, user, password, expected = sys.argv[1:]
if expected not in ("accepted", "refused"):
    sys.exit(f"[FAIL] expected 'accepted' or 'refused', got {expected!r}")

# NiFi's certificate is issued by the secret operator's CA, which this pod does not have.
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

response = requests.post(
    f"{base_url}/nifi-api/access/token",
    data={"username": user, "password": password},
    verify=False,
    timeout=30,
)
answer = f"HTTP {response.status_code}: {response.text.strip()[:200]}"

if expected == "accepted":
    if response.status_code == 201 and response.text:
        print(f"[OK] {base_url} issued a token for {user}")
        sys.exit(0)
    sys.exit(f"[FAIL] {base_url} did not issue a token for {user}: {answer}")

if response.status_code == REFUSED_STATUS and REFUSED_BODY in response.text:
    print(f"[OK] {base_url} refused {user}: {answer}")
    sys.exit(0)
if response.status_code == 201:
    sys.exit(f"[FAIL] {base_url} issued a token for {user}, expected HTTP {REFUSED_STATUS}")
sys.exit(f"[FAIL] {base_url} was expected to refuse {user} with HTTP {REFUSED_STATUS}: {answer}")
