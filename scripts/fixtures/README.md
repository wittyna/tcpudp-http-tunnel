# Local TLS test fixture

`localhost.crt` and `localhost.test-key` are **public test credentials**, used only
by the release smoke verifier on loopback interfaces. Never use them for deployment.
They are excluded from release archives, which contain only the executable.

The ECDSA P-256 certificate is self-signed, valid from 2020-01-01 through
2045-01-01, and covers only `localhost`, `127.0.0.1`, and `::1`. The smoke test
trusts it through its temporary `tls.ca_cert` configuration; it does not change
the machine's trust store. The fixture lets Windows, macOS, and Linux verify
WebTransport without installing OpenSSL, Python TLS packages, or extra tools.
