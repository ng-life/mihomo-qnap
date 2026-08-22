#!/bin/sh
# QDK sources this file from its temporary payload directory. Run qbuild under
# fakeroot so the QPKG records UID:GID 0:0 (admin:administrators on QTS).

find . -type d -exec chmod 0755 {} \; || return 1
find . -type f -exec chmod 0755 {} \; || return 1
chown -R 0:0 . || return 1
