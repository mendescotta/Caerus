#!/bin/sh
# Re-checks the libxbps facts caerus/src/backend/xbps_ffi.rs relies on:
# which calls hand back caller-owned objects (must be released) versus
# handle-cached ones (must not be), and whether the pkgdb/rpool foreach
# callbacks run on more than one thread. Run after a libxbps upgrade and
# compare with the invariants listed at the top of xbps_ffi.rs.
#
# Usage: scripts/probe-libxbps.sh      (needs libxbps-devel and a C compiler;
#                                       reads the local pkgdb, changes nothing)
set -eu
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cat > "$work/probe.c" <<'C'
#include <xbps.h>
#include <stdio.h>
#include <pthread.h>
static pthread_t seen[256]; static int nseen; static pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
static void note(void) {
	pthread_t self = pthread_self(); int known = 0;
	pthread_mutex_lock(&m);
	for (int i = 0; i < nseen; i++) if (pthread_equal(seen[i], self)) known = 1;
	if (!known && nseen < 256) seen[nseen++] = self;
	pthread_mutex_unlock(&m);
}
static int pkgdb_cb(struct xbps_handle *x, xbps_object_t o, const char *k, void *a, bool *d) { note(); return 0; }
static int repo_cb(struct xbps_repo *r, void *a, bool *d) { note(); return 0; }
static const char *own(const void *a, const void *b) { return a == b ? "cached (borrowed: never release)" : "fresh (caller owns: release)"; }
int main(void) {
	struct xbps_handle xh = {0}; xh.lock_fd = -1;
	if (xbps_init(&xh) != 0) { fprintf(stderr, "xbps_init failed\n"); return 1; }
	nseen = 0; xbps_pkgdb_foreach_cb(&xh, pkgdb_cb, NULL);       printf("xbps_pkgdb_foreach_cb threads:       %d\n", nseen);
	nseen = 0; xbps_pkgdb_foreach_cb_multi(&xh, pkgdb_cb, NULL); printf("xbps_pkgdb_foreach_cb_multi threads: %d\n", nseen);
	nseen = 0; xbps_rpool_foreach(&xh, repo_cb, NULL);           printf("xbps_rpool_foreach threads:          %d\n", nseen);
	printf("xbps_pkgdb_get_pkg:         %s\n", own(xbps_pkgdb_get_pkg(&xh, "xbps"), xbps_pkgdb_get_pkg(&xh, "xbps")));
	printf("xbps_rpool_get_pkg:         %s\n", own(xbps_rpool_get_pkg(&xh, "xbps"), xbps_rpool_get_pkg(&xh, "xbps")));
	printf("xbps_pkgdb_get_pkg_revdeps: %s\n", own(xbps_pkgdb_get_pkg_revdeps(&xh, "glibc"), xbps_pkgdb_get_pkg_revdeps(&xh, "glibc")));
	printf("xbps_pkgdb_get_pkg_files:   %s\n", own(xbps_pkgdb_get_pkg_files(&xh, "xbps"), xbps_pkgdb_get_pkg_files(&xh, "xbps")));
	printf("xbps_find_pkg_orphans:      %s\n", own(xbps_find_pkg_orphans(&xh, NULL), xbps_find_pkg_orphans(&xh, NULL)));
	xbps_end(&xh);
	return 0;
}
C
# Word splitting of the pkg-config flags is intended.
# shellcheck disable=SC2046
cc -o "$work/probe" "$work/probe.c" $(pkg-config --cflags --libs libxbps) -lpthread
printf 'libxbps %s\n' "$(pkg-config --modversion libxbps)"
"$work/probe"
