#!/usr/bin/env bash
# Reproducibly set up the pinned Microsoft MarkItDown reference environment
# outside the markitfast git repository.
set -euo pipefail

MARKITDOWN_VERSION="0.1.10"
MARKITDOWN_TAG="v0.1.10"
MARKITDOWN_SHA="06dd724d5ea980f03a25de87a02f5d25c68addd3"
REF_VENV="${MARKITFAST_REF_VENV:-/tmp/markitfast-ref-venv}"
UPSTREAM_DIR="${MARKITFAST_UPSTREAM_DIR:-/tmp/markitfast-upstream-markitdown}"
PYTHON_VERSION="${MARKITFAST_REF_PYTHON:-3.12}"

echo "Setting up reference venv at ${REF_VENV} (markitdown[all]==${MARKITDOWN_VERSION})..."
if command -v uv >/dev/null 2>&1; then
    uv venv --python "${PYTHON_VERSION}" "${REF_VENV}"
    uv pip install --python "${REF_VENV}/bin/python" "markitdown[all]==${MARKITDOWN_VERSION}"
else
    python3 -m venv "${REF_VENV}"
    "${REF_VENV}/bin/pip" install --upgrade pip
    "${REF_VENV}/bin/pip" install "markitdown[all]==${MARKITDOWN_VERSION}"
fi

echo "Cloning/checking out upstream microsoft/markitdown at ${MARKITDOWN_TAG} (${MARKITDOWN_SHA})..."
if [ ! -d "${UPSTREAM_DIR}/.git" ]; then
    git clone https://github.com/microsoft/markitdown.git "${UPSTREAM_DIR}"
fi
git -C "${UPSTREAM_DIR}" fetch --tags origin
git -C "${UPSTREAM_DIR}" checkout --detach "${MARKITDOWN_SHA}"

ACTUAL_SHA="$(git -C "${UPSTREAM_DIR}" rev-parse HEAD)"
if [ "${ACTUAL_SHA}" != "${MARKITDOWN_SHA}" ]; then
    echo "ERROR: expected ${MARKITDOWN_SHA}, got ${ACTUAL_SHA}" >&2
    exit 1
fi

echo "Reference setup complete:"
echo "  Python:   $("${REF_VENV}/bin/python" --version)"
echo "  Package:  $("${REF_VENV}/bin/python" -c 'import markitdown; print(markitdown.__version__)')"
echo "  Upstream: ${UPSTREAM_DIR} @ ${ACTUAL_SHA}"
