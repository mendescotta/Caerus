#!/bin/sh
# Re-checks the libxbps behavior caerus/src/backend/xbps_ffi.rs relies on:
# whether the pkgdb/rpool foreach callbacks run on more than one thread,
# and whether lookups return the same address on repeated calls (a hint
# about caching only; ownership must be confirmed in the libxbps source). Run after a libxbps upgrade and
# compare with the invariants listed at the top of xbps_ffi.rs.
#
# Usage: scripts/probe-libxbps.sh      (needs libxbps-devel and a C compiler;
#                                       reads the local pkgdb, changes nothing)
# Exits 2 if a check could not run (a walk failed or found nothing, a lookup
# returned no object), so a broken probe never reads as a clean result.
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
static int calls;
static int pkgdb_cb(struct xbps_handle *x, xbps_object_t o, const char *k, void *a, bool *d) { note(); __atomic_add_fetch(&calls, 1, __ATOMIC_RELAXED); return 0; }
static int repo_cb(struct xbps_repo *r, void *a, bool *d) { note(); __atomic_add_fetch(&calls, 1, __ATOMIC_RELAXED); return 0; }
static int inconclusive;
/* A walk that failed or never called back says nothing about threads. */
static void walk(const char *what, int rc) {
	if (rc != 0 || calls == 0) {
		printf("%-36s INCONCLUSIVE (rc %d, %d callbacks)\n", what, rc, calls);
		inconclusive = 1;
	} else {
		printf("%-36s %d thread(s), %d callbacks\n", what, nseen, calls);
	}
	nseen = 0; calls = 0;
}
/* Reports only whether two calls return the same address. That is a hint,
 * not proof of ownership: the same address can be a borrowed reference or
 * a newly retained one. Confirm who must release each object in the
 * libxbps source for this version before changing any release call. */
static void identity(const char *what, const void *a, const void *b) {
	if (a == NULL || b == NULL) {
		printf("%-28s INCONCLUSIVE (no object returned)\n", what);
		inconclusive = 1;
	} else {
		printf("%-28s %s\n", what, a == b ? "same address on both calls" : "different addresses");
	}
}
int main(void) {
	struct xbps_handle xh = {0}; xh.lock_fd = -1;
	if (xbps_init(&xh) != 0) { fprintf(stderr, "xbps_init failed\n"); return 1; }
	walk("xbps_pkgdb_foreach_cb:", xbps_pkgdb_foreach_cb(&xh, pkgdb_cb, NULL));
	walk("xbps_pkgdb_foreach_cb_multi:", xbps_pkgdb_foreach_cb_multi(&xh, pkgdb_cb, NULL));
	walk("xbps_rpool_foreach:", xbps_rpool_foreach(&xh, repo_cb, NULL));
	identity("xbps_pkgdb_get_pkg:", xbps_pkgdb_get_pkg(&xh, "xbps"), xbps_pkgdb_get_pkg(&xh, "xbps"));
	identity("xbps_rpool_get_pkg:", xbps_rpool_get_pkg(&xh, "xbps"), xbps_rpool_get_pkg(&xh, "xbps"));
	identity("xbps_pkgdb_get_pkg_revdeps:", xbps_pkgdb_get_pkg_revdeps(&xh, "glibc"), xbps_pkgdb_get_pkg_revdeps(&xh, "glibc"));
	identity("xbps_pkgdb_get_pkg_files:", xbps_pkgdb_get_pkg_files(&xh, "xbps"), xbps_pkgdb_get_pkg_files(&xh, "xbps"));
	identity("xbps_find_pkg_orphans:", xbps_find_pkg_orphans(&xh, NULL), xbps_find_pkg_orphans(&xh, NULL));
	xbps_rpool_release(&xh);
	xbps_end(&xh);
	if (inconclusive) fprintf(stderr, "some checks were inconclusive; see above\n");
	return inconclusive ? 2 : 0;
}
C
# Word splitting of the pkg-config flags is intended.
# shellcheck disable=SC2046
cc -o "$work/probe" "$work/probe.c" $(pkg-config --cflags --libs libxbps) -lpthread
printf 'libxbps %s\n' "$(pkg-config --modversion libxbps)"
"$work/probe"
