#!/usr/bin/env python3
# Usage: test_metastore_kerberos.py <namespace> <table> <storage location>
#
# Creates a database and two tables through a Kerberized metastore as `access-hive`, one in the
# warehouse and the one named at the storage location given, and reads both back. Then requires a client
# that skips the SASL handshake to be refused.
#
# Prints each table's location as the metastore stored it, on a line starting `location`, for the
# step that checks the directory in the storage itself.
import subprocess
import sys

from hive_metastore_client import HiveMetastoreClient
from hive_metastore_client.builders import (
    ColumnBuilder,
    DatabaseBuilder,
    SerDeInfoBuilder,
    StorageDescriptorBuilder,
    TableBuilder,
)
from thrift.protocol import TBinaryProtocol
from thrift.transport import TSocket, TTransport
from thrift_files.libraries.thrift_hive_metastore_client.ttypes import (
    AlreadyExistsException,
    FieldSchema,
    GetTableRequest,
)

PORT = 9083
DATABASE = "test_metastore"


class KerberosHiveMetastoreClient(HiveMetastoreClient):
    # Set before the client is built; `_init_protocol` is a static method of the library's.
    principal_host = None

    @staticmethod
    def _init_protocol(host, port):
        transport = TSocket.TSocket(host, int(port))
        # The metastore's principal is `hive/<principal_host>@<realm>`, which is what the client
        # asks the KDC for a ticket to, whatever address it connects to.
        transport = TTransport.TSaslClientTransport(
            transport,
            host=KerberosHiveMetastoreClient.principal_host,
            service="hive",
        )
        transport = TTransport.TBufferedTransport(transport)
        return TBinaryProtocol.TBinaryProtocol(transport)


def table(table_name, location):
    columns = [ColumnBuilder("id", "string", "col comment").build()]
    serde_info = SerDeInfoBuilder(
        serialization_lib="org.apache.hadoop.hive.ql.io.parquet.serde.ParquetHiveSerDe"
    ).build()
    storage_descriptor = StorageDescriptorBuilder(
        columns=columns,
        location=location,
        input_format="org.apache.hadoop.hive.ql.io.parquet.MapredParquetInputFormat",
        output_format="org.apache.hadoop.hive.ql.io.parquet.MapredParquetOutputFormat",
        serde_info=serde_info,
    ).build()
    return TableBuilder(
        db_name=DATABASE, table_name=table_name, storage_descriptor=storage_descriptor
    ).build()


def check_table(client, table_name, location):
    try:
        client.create_table(table(table_name, location))
    except AlreadyExistsException:
        print(f"Table {table_name} already existed")

    schema = client.get_schema(db_name=DATABASE, table_name=table_name)
    expected = [FieldSchema(name="id", type="string", comment="col comment")]
    if schema != expected:
        sys.exit(f"Table {table_name} has the schema {schema}, expected {expected}")

    stored = client.get_table_req(
        GetTableRequest(dbName=DATABASE, tblName=table_name)
    ).table
    # The metastore qualifies a location without a scheme with the default file system's.
    if not stored.sd.location.rstrip("/").endswith(location.rstrip("/").split(":", 1)[-1]):
        sys.exit(f"Table {table_name} is stored at {stored.sd.location}, expected {location}")
    print(f"location {table_name} {stored.sd.location}")


def check_unauthenticated_refused(host):
    plain = HiveMetastoreClient(host, PORT)
    try:
        plain.open()
        databases = plain.get_all_databases()
    except TTransport.TTransportException as e:
        # A SASL server reads the plain Thrift call as a malformed handshake and closes the
        # connection. NOT_OPEN would be a metastore that cannot be reached at all.
        if e.type == TTransport.TTransportException.NOT_OPEN:
            sys.exit(f"The metastore could not be reached without Kerberos, so the refusal shows nothing: {e}")
        print(f"A client without Kerberos is refused: {e}")
        return
    finally:
        plain.close()
    sys.exit(f"A client without Kerberos was answered: {databases}")


def main(namespace, storage_table, storage_location):
    host = f"hive-metastore.{namespace}.svc.cluster.local"
    KerberosHiveMetastoreClient.principal_host = f"hive.{namespace}.svc.cluster.local"

    subprocess.run(
        [
            "kinit",
            "-kt",
            "/stackable/kerberos/keytab",
            f"access-hive/access-hive.{namespace}.svc.cluster.local",
        ],
        check=True,
    )
    subprocess.run(["klist"], check=True)

    with KerberosHiveMetastoreClient(host, PORT) as client:
        client.create_database_if_not_exists(DatabaseBuilder(DATABASE).build())
        check_table(
            client,
            "one_column_table",
            f"/stackable/warehouse/location_{DATABASE}_one_column_table",
        )
        check_table(client, storage_table, storage_location)

    check_unauthenticated_refused(host)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2], sys.argv[3])
