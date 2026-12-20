# Test certificate

`untrusted.crt.pem` is a self-signed certificate for `127.0.0.1` and `localhost` that no system trusts; `untrusted.key.pem` is its key, public on purpose and used only by the tests. The test server of `sync.rs` presents it to show that pinax refuses a certificate the system does not trust.

Made with:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 36500 \
  -subj "/CN=pinax untrusted test" \
  -addext "subjectAltName=IP:127.0.0.1,DNS:localhost" \
  -addext "basicConstraints=critical,CA:FALSE" -addext "extendedKeyUsage=serverAuth" \
  -keyout untrusted.key.pem -out untrusted.crt.pem
```
