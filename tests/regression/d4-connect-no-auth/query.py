#!/usr/bin/env python
# usage: query.py <sc://host:port>; runs a query that executes a Python UDF on the server.
import sys

from pyspark.sql import SparkSession
from pyspark.sql.functions import lit, udf

spark = SparkSession.builder.remote(sys.argv[1]).getOrCreate()
print(
    spark.range(1)
    .select(
        udf(
            # Runs on the server, inside a one-line UDF, where a with block does not fit.
            lambda _: open(  # noqa: SIM115
                "/var/run/secrets/kubernetes.io/serviceaccount/namespace"
            ).read()
        )(lit(1))
    )
    .collect()
)
