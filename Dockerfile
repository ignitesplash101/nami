FROM node:22-slim AS frontend-build

WORKDIR /frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM python:3.12-slim

# UV_COMPILE_BYTECODE compiles the dependency tree's bytecode into the IMAGE
# LAYER. Without it every cold start recompiles pandas/numpy/scipy/sklearn/
# yfinance into a container-local __pycache__ that dies with the instance —
# pure repeated work at min-instances=0. Costs image size, saves cold-start time.
ENV PYTHONUNBUFFERED=1 \
    PIP_NO_CACHE_DIR=1 \
    UV_LINK_MODE=copy \
    UV_COMPILE_BYTECODE=1 \
    TQDM_DISABLE=1 \
    PYTHONPATH=/app

WORKDIR /app

# uv (deterministic Python dep manager)
RUN pip install --no-cache-dir uv==0.5.*

# Deps layer (cached when pyproject.toml / uv.lock are unchanged).
# --no-install-project means uv doesn't try to read README.md (referenced by pyproject's
# `readme` field) for project metadata, which would fail in this layer since README isn't
# copied yet. PYTHONPATH=/app makes `from app.foo import ...` resolve against /app/app/.
COPY pyproject.toml uv.lock ./
RUN uv sync --frozen --no-dev --no-install-project

# App code layer (cache busts here when code changes; fast rebuild)
COPY app/ ./app/
RUN .venv/bin/python -m compileall -q app
COPY data/ ./data/
COPY docs/ ./docs/
COPY --from=frontend-build /frontend/dist ./frontend/dist

EXPOSE 8080

# `exec` promotes uvicorn to PID 1 so Cloud Run's SIGTERM triggers graceful
# shutdown / in-flight SSE draining instead of hanging until SIGKILL.
# `--timeout-keep-alive 120` exceeds Google Front End's backend idle pool
# timeout (avoiding intermittent 502/connection-reset races from uvicorn's
# 5s default); `--proxy-headers` honors Cloud Run's X-Forwarded-* headers.
CMD ["sh", "-c", "exec .venv/bin/uvicorn app.api.main:api --host 0.0.0.0 --port ${PORT:-8080} --timeout-keep-alive 120 --timeout-graceful-shutdown 30 --proxy-headers --forwarded-allow-ips='*'"]
