"""Throwaway: put the debug programs of this checkout into a signed app, as the packager does it."""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path[:0] = [str(ROOT / "packaging/macos"), str(ROOT / "build-support")]
import local_app as local  # noqa: E402

target = Path(sys.argv[1])
quiet = dict(check=True, capture_output=True)
with tempfile.TemporaryDirectory(prefix="mac-show-") as folder:
    scratch = Path(folder).resolve()
    key, certificate, identity, request = (scratch / name for name in ("key.pem", "certificate.pem", "identity.p12", "request.cnf"))
    request.write_text("[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n[dn]\nCN=Meldow trial signing\n"
                       "[ext]\nbasicConstraints=critical,CA:false\nkeyUsage=critical,digitalSignature\n"
                       "extendedKeyUsage=critical,codeSigning\n")
    subprocess.run(["/usr/bin/openssl", "req", "-x509", "-newkey", "rsa:2048", "-sha256", "-days", "2", "-nodes",
                    "-keyout", key, "-out", certificate, "-config", request], **quiet)
    subprocess.run(["/usr/bin/openssl", "pkcs12", "-export", "-inkey", key, "-in", certificate, "-out", identity,
                    "-passout", "pass:throwaway"], **quiet)
    app = scratch / local.I["macos"]["app"]
    local.stage_app(app, ROOT / "target/debug", "0.4.18-test", 99)
    with local.self_signed_identity(identity, "throwaway", scratch) as fingerprint:
        local.sign_local(app, scratch, fingerprint)
        local.verify_local(app, fingerprint)
    subprocess.run(["/usr/bin/ditto", app, target], check=True)
subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", target], check=True)
print("the app is signed")
