#!/usr/bin/env python
# The directory's user with the right password, against a directory whose certificate Superset must
# not trust. Superset answers an unreachable directory with the same 401, so the caller also reads
# the reason from Superset's log.
import requests

response = requests.post(
    "http://superset-node:8088/api/v1/security/login",
    json={"username": "integrationtest", "password": "integrationtest", "provider": "ldap", "refresh": True},
    timeout=30,
)
assert response.status_code == 401 and response.json() == {"message": "Not authorized"}, (
    f"The login against an untrusted certificate got HTTP {response.status_code}: {response.text}"
)
print("[OK] integrationtest is refused while the directory serves a certificate from another CA")
