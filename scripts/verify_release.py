"""Check the serving revision and public discovery contract after both deployments."""

import argparse
import json
import re
import subprocess
import time
from http.client import HTTPSConnection
from pathlib import Path
from urllib.parse import urlsplit


def serving_origin(service, region, status_file=None):
    if status_file is None:
        description = subprocess.check_output([
            "gcloud", "run", "services", "describe", service, "--region", region,
            "--format=json(status.url,status.latestCreatedRevisionName,status.latestReadyRevisionName,status.traffic)",
        ])
    else:
        description = status_file.read_bytes()
    status = json.loads(description)["status"]
    revision = status["latestReadyRevisionName"]
    percent = sum(
        int(route.get("percent", 0))
        for route in status["traffic"]
        if route.get("revisionName") == revision
    )
    print(json.dumps({"revision": revision, "traffic_percent": percent}), flush=True)
    if revision != status["latestCreatedRevisionName"] or percent != 100:
        raise RuntimeError("Latest revision is not serving all traffic")
    return status["url"].rstrip("/")


def probe(origin, path, fields, expected=200, payload=None):
    url = urlsplit(origin)
    if url.scheme != "https" or not url.hostname or url.path or url.username:
        raise ValueError("Expected an HTTPS service origin")
    conn = HTTPSConnection(url.hostname, url.port, timeout=25)
    method = "POST" if payload is not None else "GET"
    try:
        conn.request(method, path, None if payload is None else json.dumps(payload),
                     {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"})
        response = conn.getresponse()
        mime = response.getheader("Content-Type", "")
        challenge = response.getheader("WWW-Authenticate", "")
        if response.status != expected or mime.split(";")[0].strip() != "application/json":
            raise RuntimeError(f"{method} {path} returned {response.status} {mime}")
        body = json.loads(response.read(65536))
        proof = {"method": method, "path": path, "status": response.status, "type": mime,
                 "body": {key: body.get(key) for key in fields}}
        if challenge:
            proof["WWW-Authenticate"] = challenge
        print(json.dumps(proof, sort_keys=True), flush=True)
        return body, challenge
    finally:
        conn.close()


def verify(service, region, version, status_file=None, public_origin=None):
    service_url = serving_origin(service, region, status_file)
    origin = (public_origin or service_url).rstrip("/")
    print(json.dumps({"service_url": service_url, "probe_origin": origin}), flush=True)
    status, _ = probe(origin, "/api/status", ["ready", "prompt_version"])
    metadata = "/.well-known/oauth-protected-resource"
    resource, _ = probe(origin, metadata, ["resource", "authorization_servers"])
    issuer, _ = probe(origin, "/.well-known/oauth-authorization-server",
                      ["issuer", "registration_endpoint", "code_challenge_methods_supported"])
    error, challenge = probe(origin, "/mcp", ["error", "detail", "resource_metadata"], 401,
                             {"jsonrpc": "2.0", "id": 1, "method": "ping"})
    if status.get("ready") is not True or status.get("prompt_version") != version:
        raise RuntimeError("Service readiness or prompt version mismatch")
    if resource.get("resource") != origin + "/mcp" or origin not in resource.get("authorization_servers", []):
        raise RuntimeError("Protected resource mismatch")
    if (issuer.get("issuer") != origin or issuer.get("registration_endpoint") != origin + "/oauth/register"
            or issuer.get("code_challenge_methods_supported") != ["S256"]):
        raise RuntimeError("Authorization server metadata mismatch")
    if (error.get("resource_metadata") != origin + metadata or not challenge.startswith("Bearer ")
            or f'resource_metadata="{origin}{metadata}"' not in challenge):
        raise RuntimeError("Missing protected resource challenge")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("service", nargs="?")
    parser.add_argument("region", nargs="?")
    parser.add_argument("--status-file", type=Path)
    parser.add_argument("--origin")
    args = parser.parse_args()
    if args.status_file is None and not (args.service and args.region):
        parser.error("Provide the service and region or --status-file")
    source = Path("backend/crates/nami-core/src/lib.rs").read_text(encoding="utf-8")
    prompt = re.search(r'pub const PROMPT_VERSION: &str = "([^"]+)"', source).group(1)
    for attempt in range(3):
        try:
            verify(args.service, args.region, prompt, args.status_file, args.origin)
            break
        except (OSError, RuntimeError, ValueError, KeyError, subprocess.CalledProcessError):
            if attempt == 2:
                raise
            time.sleep(5)
