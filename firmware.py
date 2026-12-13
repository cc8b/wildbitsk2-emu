"""Fetch only the pinned K2 MMU flash image and display font for local use."""
import gzip
import hashlib
from pathlib import Path
from urllib.request import Request, urlopen

BASE = "https://www.white-flame.com/foenijs/"
DESTINATION = Path(__file__).resolve().parent / "build/firmware"
FILES = {
    "roms/flash2.bin": (524288, "df7ca62bade8e6deb883293d71848f56ed3aa4628f86239449f1cb8af268ca21"),
    "fonts/f256jr_std-charset.fnt": (2048, "e82f78d836a8484f4f3f1ec2f13faaf2caf4ec1203f96eb9a19143f4a9265a78"),
}


def install(destination=DESTINATION):
    destination.mkdir(parents=True, exist_ok=True)
    for resource, (size, digest) in FILES.items():
        path = destination / Path(resource).name
        if path.exists():
            with path.open("rb") as source:
                data = source.read(size + 1)
        else:
            request = Request(BASE + resource, headers={"Accept-Encoding": "gzip"})
            with urlopen(request, timeout=30) as response:
                if response.headers.get("Content-Encoding") == "gzip":
                    with gzip.GzipFile(fileobj=response) as source:
                        data = source.read(size + 1)
                else:
                    data = response.read(size + 1)
        if len(data) != size or hashlib.sha256(data).hexdigest() != digest:
            raise SystemExit(f"Unexpected K2 data for {resource}. No file was replaced. "
                             "Use --flash and --font to run with your own files.")
        if not path.exists():
            with path.open("xb") as output:
                output.write(data)
        print(f"Verified {path.name} ({size} bytes)")


if __name__ == "__main__":
    try:
        install()
    except (OSError, EOFError) as error:
        raise SystemExit(f"Could not install the firmware ({error}). "
                         "Use --flash and --font to run with local files.") from error
