"""Check the serving revision, health/readiness, security headers, and public discovery contract."""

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


def probe_spa_security_headers(origin):
    url = urlsplit(origin)
    if url.scheme != "https" or not url.hostname or url.path or url.username:
        raise ValueError("Expected an HTTPS service origin")
    conn = HTTPSConnection(url.hostname, url.port, timeout=25)
    try:
        conn.request("GET", "/", None, {"Accept": "text/html"})
        response = conn.getresponse()
        csp = response.getheader("Content-Security-Policy", "")
        coop = response.getheader("Cross-Origin-Opener-Policy", "")
        cache = response.getheader("Cache-Control", "")
        response.read(4096)
        print(json.dumps({
            "method": "GET",
            "path": "/",
            "status": response.status,
            "has_csp": bool(csp),
            "coop": coop,
            "cache_control": cache,
        }, sort_keys=True), flush=True)
        if response.status != 200 or not csp or coop != "same-origin":
            raise RuntimeError("SPA root missing expected 200 status, CSP, or COOP header")
    finally:
        conn.close()


def verify(service, region, version, status_file=None, public_origin=None):
    service_url = serving_origin(service, region, status_file)
    origin = (public_origin or service_url).rstrip("/")
    print(json.dumps({"service_url": service_url, "probe_origin": origin}), flush=True)
    health, _ = probe(origin, "/api/health", ["status"])
    ready, _ = probe(origin, "/api/ready", ["ready"])
    status, _ = probe(origin, "/api/status", ["ready", "prompt_version"])
    probe_spa_security_headers(origin)
    metadata = "/.well-known/oauth-protected-resource"
    resource, _ = probe(origin, metadata, ["resource", "authorization_servers"])
    issuer, _ = probe(origin, "/.well-known/oauth-authorization-server",
                      ["issuer", "registration_endpoint", "code_challenge_methods_supported"])
    error, challenge = probe(origin, "/mcp", ["error", "detail", "resource_metadata"], 401,
                             {"jsonrpc": "2.0", "id": 1, "method": "ping"})
    if health.get("status") != "ok" or ready.get("ready") is not True:
        raise RuntimeError("Service health or readiness probe failed")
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
    match = re.search(r'pub const PROMPT_VERSION: &str = "([^"]+)"', source)
    if not match:
        raise RuntimeError("Could not find PROMPT_VERSION in backend/crates/nami-core/src/lib.rs")
    prompt = match.group(1)
    for attempt in range(3):
        try:
            verify(args.service, args.region, prompt, args.status_file, args.origin)
            break
        except (OSError, RuntimeError, ValueError, KeyError, subprocess.CalledProcessError):
            if attempt == 2:
                raise
            time.sleep(5)
