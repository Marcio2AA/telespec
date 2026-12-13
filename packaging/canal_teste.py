"""Escolhe canais AO VIVO para os testes de fumaça do CI.

Uso: python3 packaging/canal_teste.py twitch|kick
Imprime o login/slug de um canal que está no ar agora (confere de novo antes de devolver),
ou nada se não achar (o teste então pula essa plataforma). Só usa a biblioteca padrão.
"""
import json
import sys
import time
import urllib.request

GQL = "https://gql.twitch.tv/gql"
GQL_CLIENT_ID = "kimne78kx3ncx6brgo4mv6wki5h1ko"
UA = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36"


def _req(url, data=None, headers=None):
    req = urllib.request.Request(url, data=json.dumps(data).encode() if data else None,
                                 headers={"User-Agent": UA, **(headers or {})})
    with urllib.request.urlopen(req, timeout=15) as r:
        return json.load(r)


def twitch() -> str:
    q = {"query": "{streams(first:20){edges{node{broadcaster{login}}}}}"}
    for attempt in range(5):
        try:
            edges = _req(GQL, q, {"Client-ID": GQL_CLIENT_ID})["data"]["streams"]["edges"]
        except Exception as e:  # noqa: BLE001
            print(f"twitch: tentativa {attempt + 1}: {e}", file=sys.stderr)
            edges = []
        for e in edges:
            login = e["node"]["broadcaster"]["login"]
            check = {"query": '{user(login:"%s"){stream{id}}}' % login}
            try:
                if (_req(GQL, check, {"Client-ID": GQL_CLIENT_ID})["data"]["user"] or {}).get("stream"):
                    return login
            except Exception:  # noqa: BLE001
                continue
        time.sleep(5)
    return ""


def kick() -> str:
    for attempt in range(5):
        try:
            lives = _req("https://web.kick.com/api/v1/livestreams?limit=10&sort=viewer_count_desc")["data"]["livestreams"]
        except Exception as e:  # noqa: BLE001
            print(f"kick: tentativa {attempt + 1}: {e}", file=sys.stderr)
            lives = []
        for x in lives:
            slug = x["channel"]["slug"]
            try:
                if (_req(f"https://kick.com/api/v2/channels/{slug}").get("livestream") or {}).get("is_live"):
                    return slug
            except Exception:  # noqa: BLE001
                continue
        time.sleep(5)
    return ""


if __name__ == "__main__":
    print({"twitch": twitch, "kick": kick}[sys.argv[1]]())
