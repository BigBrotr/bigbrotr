# Test TLS data

The TLS front of the net tests (`crates/net/tests/common/tls.rs`) serves one of the certificates below with the key
`leaf.key.der`. Only a test that gives its guard `ca.der` as the trust roots (`Guard::with_roots`) can accept one; no
build trusts `ca.der` (`docs/spec/census.md#dial-guard`, "How the vectors run").

| File | What it is |
|---|---|
| `ca.der` | The test CA: EC P-256, `CN=BigBrotr test CA`, `basicConstraints=critical,CA:TRUE`, valid to 9999 |
| `leaf.der` | The leaf for `relay.test`, signed by the test CA: `basicConstraints=critical,CA:FALSE` (webpki refuses a CA as a leaf), `subjectAltName=DNS:relay.test`, valid to 9999 |
| `expired.der` | The same leaf, valid only from 2000-01-01 to 2000-01-02 |
| `self-signed.der` | A leaf for `relay.test` signed by its own key, not by the test CA, valid to 9999 |
| `leaf.key.der` | The key of the three leaves, PKCS#8 |

The key of the CA is deleted after it signs the leaves: it is never committed, so even a build that trusted `ca.der`
would accept only these leaves. `-not_before` and `-not_after` need OpenSSL 3.4 or later; 99991231235959Z is the RFC
5280 value for "no well-defined expiration", so the only date in the files that a test meets is the past `notAfter` of
`expired.der`.

Make them again in a scratch directory outside the repository, then copy the five DER files here:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -keyout ca.key -out ca.pem \
  -subj "/CN=BigBrotr test CA" -addext basicConstraints=critical,CA:TRUE \
  -addext keyUsage=critical,keyCertSign -not_after 99991231235959Z
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -keyout leaf.key -out leaf.csr \
  -subj "/CN=relay.test"
printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:relay.test\n' > leaf.ext
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -not_after 99991231235959Z -extfile leaf.ext -out leaf.pem
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -not_before 20000101000000Z -not_after 20000102000000Z \
  -extfile leaf.ext -out expired.pem
rm ca.key
openssl req -x509 -key leaf.key -out self-signed.pem -subj "/CN=relay.test" \
  -addext basicConstraints=critical,CA:FALSE -addext subjectAltName=DNS:relay.test -not_after 99991231235959Z
openssl verify -x509_strict -CAfile ca.pem leaf.pem
for f in ca leaf expired self-signed; do openssl x509 -in $f.pem -outform DER -out $f.der; done
openssl pkcs8 -topk8 -nocrypt -in leaf.key -outform DER -out leaf.key.der
```
