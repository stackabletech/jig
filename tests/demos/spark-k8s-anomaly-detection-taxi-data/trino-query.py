# Runs inside the Trino coordinator, through `trino-query.sh`, with the admin password on stdin.
# Counts what the Spark job wrote to the Iceberg table, as the Trino `admin` user Superset uses.
import base64
import json
import ssl
import sys
import time
import urllib.request

password = sys.stdin.readline().rstrip("\n")
auth = base64.b64encode(f"admin:{password}".encode()).decode()
# The server certificate is for the Service names, not localhost, and its CA is in a PKCS#12
# truststore Python cannot read, so it is not verified.
context = ssl._create_unverified_context()


def request(method, url, body=None):
    req = urllib.request.Request(url, data=body, method=method)
    req.add_header("Authorization", f"Basic {auth}")
    req.add_header("X-Trino-User", "admin")
    with urllib.request.urlopen(req, context=context, timeout=60) as response:
        return json.load(response)


def query(sql):
    result = request("POST", "https://localhost:8443/v1/statement", sql.encode())
    rows = []
    while True:
        if "error" in result:
            sys.exit(f"{sql}: {result['error'].get('message')}")
        rows += result.get("data", [])
        if "nextUri" not in result:
            return rows
        time.sleep(0.2)
        result = request("GET", result["nextUri"])


def count(sql):
    n = query(sql)[0][0]
    print(f"{n:>6}  {sql}")
    return n


scored = count("SELECT count(*) FROM prediction.ad.iforest")
anomalies = count("SELECT count(*) FROM prediction.ad.iforest WHERE pred = -1")
# The job's UDF writes 0 for a row the model could not score and carries on, so a model that
# fails on every row still writes a full table and the job succeeds.
unscored = count("SELECT count(*) FROM prediction.ad.iforest WHERE pred NOT IN (-1, 1)")

# The job fits the model with contamination=0.005, so a tenth of the rows is far more anomalies
# than a working model reports, and a model that flags everything fails here.
if scored == 0 or anomalies == 0 or anomalies >= scored / 10 or unscored != 0:
    sys.exit(
        "expected scored rows, a few of them anomalies, and none the model could not score"
    )
