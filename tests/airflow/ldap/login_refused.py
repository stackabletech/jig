#!/usr/bin/env python
# The directory's user with the right password, against a directory whose certificate Airflow must
# not trust. Airflow answers an unreachable directory the same way, so the caller also reads the
# reason from the webserver's log.
import re

import requests

BASE = "http://airflow-webserver:8080"
REFUSED = "Invalid login. Please try again."

session = requests.Session()
form = session.get(f"{BASE}/auth/login/", timeout=30)
csrf = re.search(r'name="csrf_token"[^>]*value="([^"]+)"', form.text)
assert csrf, "The login form has no csrf_token"
page = session.post(
    f"{BASE}/auth/login/",
    data={
        "username": "integrationtest",
        "password": "integrationtest",
        "csrf_token": csrf.group(1),
    },
    timeout=30,
)
assert page.url == f"{BASE}/auth/login/" and REFUSED in page.text, (
    f"The login against an untrusted certificate ended on {page.url} without {REFUSED!r}"
)
assert "_token" not in session.cookies, (
    "The login against an untrusted certificate was handed an API token cookie"
)
print(
    "[OK] integrationtest is refused while the directory serves a certificate from another CA"
)
