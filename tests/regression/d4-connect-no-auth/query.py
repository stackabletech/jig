#!/usr/bin/env python
# usage: query.py <sc://host:port>; runs a query that executes a Python UDF on the server.
import sys
from pyspark.sql import SparkSession
from pyspark.sql.functions import udf, lit

spark = SparkSession.builder.remote(sys.argv[1]).getOrCreate()
print(
    spark.range(1)
    .select(
        udf(
            lambda _: open(
                "/var/run/secrets/kubernetes.io/serviceaccount/namespace"
            ).read()
        )(lit(1))
    )
    .collect()
)
