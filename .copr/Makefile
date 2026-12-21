.PHONY: srpm

spec ?= packaging/rpm/dropline.spec
outdir ?= .

srpm:
	@if [ "$$(id -u)" -eq 0 ] && command -v dnf >/dev/null 2>&1; then \
		dnf -y install rpm-build cargo rust zstd python3 git curl desktop-file-utils || true; \
	fi
	bash packaging/rpm/build-srpm.sh "$(spec)" "$(outdir)"
