"""Raw root setup sources used by byte staging and the source walk."""
import json
import re
from pathlib import Path, PurePosixPath


class RootSetupSources:
    def __init__(self, manifest):
        if not isinstance(manifest, str) or PurePosixPath(manifest).is_absolute() or any(part in ("", ".", "..") for part in manifest.split("/")):
            raise ValueError("root setup declarations must stay in the checkout")
        self.manifest = manifest

    def read(self, root):
        document = json.loads((root / self.manifest).read_text())
        if (not isinstance(document, dict) or set(document) != {"version", "files"}
                or type(document["version"]) is not int or document["version"] != 1
                or not isinstance(document["files"], list) or not 0 < len(document["files"]) <= 32):
            raise ValueError("invalid root setup sources")
        result = []
        names = set()
        for item in document["files"]:
            if (not isinstance(item, dict) or set(item) != {"source", "name", "root"} or item["root"] is not True
                    or not isinstance(item["name"], str) or item["name"] in names
                    or re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}", item["name"]) is None
                    or not isinstance(item["source"], str) or "\\" in item["source"] or "\0" in item["source"]
                    or not item["source"].startswith("root/")
                    or PurePosixPath(item["source"]).is_absolute()
                    or any(part in ("", ".", "..") for part in item["source"].split("/"))):
                raise ValueError("invalid root setup source entry")
            path = root / item["source"]
            if not path.is_file() or path.resolve() != path.absolute():
                raise ValueError("root setup sources must be regular checkout files")
            result.append((item["name"], path.read_bytes()))
            names.add(item["name"])
        return tuple(result)
