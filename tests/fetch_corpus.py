"""Download the PDFs that the test suites of other projects ship, for tests/corpus.rs.

    python tests/fetch_corpus.py target/corpus

The files keep their own licences, so they are not part of this repository.
Archives are pinned by hash, and only their PDF files are written.
"""

import hashlib
import io
import re
import sys
import tarfile
import urllib.request
from pathlib import Path, PurePosixPath

HOST = "https://files.pythonhosted.org/packages/"
ARCHIVES = {
    "23/b6/f2dde23c2070a187bce4dfc9099c7fa93659dec4ab2d67817e36fd67b1fd/pikepdf-10.20.1.tar.gz":
        "32b48c5a7b6b4ef62f85037762e8190546a3b8e7172a6aea50d655896ab8eaba",
    "34/eb/29d0fc2724ebf0d78be78e6d3f48b2eb3bb44440136b666a0becc2ce99b9/pypdf-7.4.2.tar.gz":
        "f1051628b0743fbbb547b7d2a2cfac8a66dafd038605502b8a0f5fd815ce9f59",
    "0a/a0/3e3f62eee1e90d5b245a2b21bd5099c53c2d95bb7821db30c6bf415b3a6d/pyhanko-0.38.2.tar.gz":
        "2c18ab33367ee8df2df81637a2a321951d769ed7194d9c5aa04a5b5041c33d82",
    "60/f1/863048a77d6b2bbf8e70e9f6ea98a9c2a530e13b4e05a01b9939f008e3d8/ocrmypdf-17.16.1.tar.gz":
        "e486ea75e3c510bc7ee40dc6bf1f1c88248f413e3956c7ceeabb11ad3ff81e5a",
    "f4/5c/120b78640d461f7673a58ec43222a4cb52d487ab1783ab98aae4552fb7ac/pdfannots-0.6.tar.gz":
        "57210d19e98c98c5ac70e21d07657c632d4b0f16caff5e6e687b910733608238",
    "30/3d/0075a2e881a2b34b3eda9a433abc3dbdbc198ec6a5b50b7486ca0cc515a4/pypdfium2-5.16.1.tar.gz":
        "d0fb82bc5746fffd19943b2b71a0d982f73d833926a52a607a5bbb83c81b200a",
}


def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    seen = set()
    for path, expected in ARCHIVES.items():
        with urllib.request.urlopen(HOST + path, timeout=60) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != expected:
            sys.exit(f"{path}: unexpected content")
        project = path.rsplit("/", 1)[1].split("-")[0]
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            for member in archive:
                if not (member.isfile() and member.name.lower().endswith(".pdf")):
                    continue
                pdf = archive.extractfile(member).read()
                digest = hashlib.sha256(pdf).hexdigest()[:8]
                if digest in seen:
                    continue
                seen.add(digest)
                stem = re.sub(r"[^\w-]", "_", PurePosixPath(member.name).stem, flags=re.A)
                (out / f"{project}-{stem[:50]}-{digest}.pdf").write_bytes(pdf)
    print(f"{len(seen)} files")


main()
