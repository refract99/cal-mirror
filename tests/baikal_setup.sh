#!/bin/bash
# Run inside a ckulka/baikal:nginx container: makes user owner (password pw) with calendars c1 to c40.
set -e
cd /var/www/baikal
V=$(grep -rhoE "BAIKAL_VERSION['\", ]+[0-9.]+" Core/Distrib.php | grep -oE '[0-9.]+$'); echo version $V
cat > config/baikal.yaml <<Y
system:
    configured_version: $V
    timezone: America/New_York
    card_enabled: true
    cal_enabled: true
    invite_from: ''
    dav_auth_type: Digest
    admin_passwordhash: x
    failed_access_message: 'user %u authentication failure for Baikal'
    auth_realm: BaikalDAV
    base_uri: ''
database:
    encryption_key: abcdef
    backend: sqlite
    sqlite_file: /var/www/baikal/Specific/db/db.sqlite
Y
rm -f Specific/db/db.sqlite; sqlite3 Specific/db/db.sqlite < Core/Resources/Db/SQLite/db.sql
D=$(printf 'owner:BaikalDAV:pw' | md5sum | cut -d' ' -f1)
sqlite3 Specific/db/db.sqlite "INSERT INTO users(username,digesta1) VALUES('owner','$D'); INSERT INTO principals(uri,email,displayname) VALUES('principals/owner','me@one.example','Owner');"
for i in $(seq 1 40); do sqlite3 Specific/db/db.sqlite "INSERT INTO calendars(id,synctoken,components) VALUES($i,1,'VEVENT,VTODO'); INSERT INTO calendarinstances(calendarid,principaluri,access,displayname,uri,calendarorder,transparent) VALUES($i,'principals/owner',1,'Cal $i','c$i',0,0);"; done
chown -R nginx:nginx Specific config 2>/dev/null || chown -R www-data:www-data Specific config; touch Specific/INSTALL_DISABLED
