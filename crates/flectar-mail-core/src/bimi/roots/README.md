# Mark certificate roots

The root certificates of the authorities that check logos, as the BIMI Group
lists them on <https://bimigroup.org/vmc-issuers/>. Each authority publishes
its own. They were downloaded on 2026-12-23, compared with the list again on
2026-12-27, and are in DER form. A mark certificate that doesn't lead to one of
these shows no logo.

| File | Subject | SHA-256 | Until |
| --- | --- | --- | --- |
| `digicert.der` | DigiCert Verified Mark Root CA | `504386c9ee8932fecc95fade427f69c3e2534b7310489e300fee448e33c46b42` | 2049 |
| `globalsign.der` | GlobalSign Verified Mark Root R42 | `cd122cb877c6928b9017b0f0b80dbd508196300bbd03cd7356c3beef524e7e0b` | 2042 |
| `godaddy.der` | GoDaddy Verified Mark Root CA - VMCR1 | `6ae4f0b06b187a7fc2b5815d252b637629734ae64a409ccbb53b14a352563d61` | 2040 |
| `ssl-com-ecc.der` | SSL.com VMC ECC Root CA 2024 | `1b82e7f4910b51e3e802a493acdc17ff58eac8b9eb7c09b52ac6cd2efb83598c` | 2048 |
| `ssl-com-rsa.der` | SSL.com VMC RSA Root CA 2024 | `8f9d1b7698886782a599b48510651c66a1aa0c5ca3192097bdc68534154bd30d` | 2048 |
