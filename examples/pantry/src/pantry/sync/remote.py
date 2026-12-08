import json

import requests
from rich.console import Console

from . import _cache


def fetch(url: str) -> dict:
    cached = _cache.lookup(url)
    if cached is not None:
        return cached
    response = requests.get(url, timeout=5)
    Console().print(response.status_code)
    return parse(response.text)


def parse(text: str) -> dict:
    return json.loads(text)
