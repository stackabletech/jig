#!/usr/bin/env python
# Ask NiFi for an access token, and fail with its answer unless it issued one.
#
#   login.py <base url> <user> <password>
#
# A refusal is claimed by the step's `rejected:`, from the answer this prints, so a NiFi that is down
# cannot pass as one that refused the login.
import sys

import requests
import urllib3

base_url, user, password = sys.argv[1:]

# NiFi's certificate is issued by the secret operator's CA, which this pod does not have.
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

response = requests.post(
    f"{base_url}/nifi-api/access/token",
    data={"username": user, "password": password},
    verify=False,
    timeout=30,
)
answer = f"HTTP {response.status_code}: {response.text.strip()[:200]}"

if response.status_code == 201 and response.text:
    print(f"[OK] {base_url} issued a token for {user}")
    sys.exit(0)
sys.exit(f"[FAIL] {base_url} did not issue a token for {user}: {answer}")
