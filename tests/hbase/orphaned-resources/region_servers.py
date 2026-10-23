#!/usr/bin/env python3
# Usage: region_servers.py <namespace> <region server pod>...
#
# The active master's live region servers have to be exactly the given pods. A region server
# registers under its pod's Listener Service, `<pod>-listener`. One that was shut down stays in the
# master's dead list, so that list says nothing here.
import sys

import requests


def main() -> None:
    namespace, expected = sys.argv[1], sorted(sys.argv[2:])
    url = (
        f"http://test-hbase-master-default-0.test-hbase-master-default-headless."
        f"{namespace}.svc.cluster.local:16010/jmx?qry=Hadoop:service=HBase,name=Master,sub=Server"
    )
    response = requests.get(url, timeout=10)
    response.raise_for_status()
    server = response.json()["beans"][0]
    if server["tag.isActiveMaster"] != "true":
        sys.exit("test-hbase-master-default-0 is not the active master")

    # `<host>,<port>,<start code>` joined by `;`, the host being `<pod>-listener.<namespace>...`.
    live = sorted(
        entry.split(".")[0].removesuffix("-listener")
        for entry in server["tag.liveRegionServers"].split(";")
        if entry
    )
    if live != expected:
        sys.exit(f"expected live region servers {expected}, the master lists {live}")
    print(f"live region servers {live}")


if __name__ == "__main__":
    main()
