"""Verify MediaStore routing and a fresh app's private media view on one device.

The test refuses to replace an installed app, existing app data or an existing
module profile. It only removes paths and media rows created by this invocation.
"""
import argparse
import importlib.util
import json
import re
import shlex
import tempfile
import time
import uuid
from pathlib import Path

root = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--serial', required=True, help='ADB device serial')
parser.add_argument('--apk', type=Path, default=root / 'tests/storage-redirect-test/app/build/outputs/apk/debug/storageRedirectTestApp-debug.apk')
parser.add_argument('--sandbox-only', action='store_true')
parser.add_argument('--own-only', action='store_true', help='Skip MediaStore and verify the app-private media view')
parser.add_argument('--media-only', action='store_true', help='Skip the app-private media view check')
parser.add_argument('--legacy-sandbox', action='store_true', help='Verify existing sandbox media stays visible')
parser.add_argument('--simulate-uid-gap', action='store_true', help='Remove only the test app from the UID cache before launch')
args = parser.parse_args()
if sum((args.own_only, args.media_only, args.legacy_sandbox)) > 1:
    parser.error('--own-only, --media-only and --legacy-sandbox are mutually exclusive')
if args.simulate_uid_gap and not (args.sandbox_only and args.media_only):
    parser.error('--simulate-uid-gap requires --sandbox-only --media-only')
spec = importlib.util.spec_from_file_location('srx_recovery', root / '.github/tests/run-storage-view-recovery.py')
recovery = importlib.util.module_from_spec(spec)
spec.loader.exec_module(recovery)
serial = args.serial
package = 'me.fakerqu.test.storageredirect'
module = '/data/adb/modules/storage.redirect.x'
config = f'{module}/config/apps/{package}.json'
token = uuid.uuid4().hex[:10]
control = f'CodexSRXMediaControl-{token}'
source = f'CodexSRXMediaSource-{token}'
target = f'CodexSRXMediaTarget-{token}'
sandbox = f'CodexSRXMediaSandbox-{token}'
names = [f'codex-srx-{kind}-{token}.jpg' for kind in ('control', 'mapped', 'sandbox')]
download_source = f'CodexSRXDownloadSource-{token}'
download_target = f'CodexSRXDownloadTarget-{token}'
download_names = [f'codex-srx-{kind}-{token}.bin' for kind in ('mapped', 'sandbox')]
directories = [f'/data/media/0/Pictures/{name}' for name in (control, source, target, sandbox)]
directories += [f'/data/media/0/Download/{name}' for name in (download_source, download_target)]
appdirs = [f'/data/media/0/Android/{kind}/{package}' for kind in ('data', 'media', 'obb')]
uris = []
installed = False
created_directories = False
created_config = False
cleanup_errors = []
test_pids = set()
attempted_media = set()

with tempfile.TemporaryDirectory(prefix='codex-srx-media-output-') as output:
    dev = recovery.Device(serial, Path(output))
    def quote(value):
        return shlex.quote(value)
    def run_case(case, **kwargs):
        result = dev.app_case(0, f'{case}-{uuid.uuid4().hex}', case, timeout=35, **kwargs)
        print(result.strip(), flush=True)
        if not result.startswith(f'PASS [{case}]'):
            raise RuntimeError(f'{case} failed')
        return result
    def remember_pid():
        result = dev.adb('shell', f'pidof {package} || true').strip()
        test_pids.update(int(value) for value in result.split() if value.isdigit())
    def create_and_exercise(kind, folder, filename, expected_path, unexpected_path=None, media='image'):
        payload = f'srx-{kind}-{token}-initial'
        modified = f'srx-{kind}-{token}-updated'
        top = 'Pictures' if media == 'image' else 'Download'
        attempted_media.add((filename, 'images/media' if media == 'image' else 'downloads'))
        result = run_case(f'mediastore_create_{media}', file_name=filename, relative_path=f'{top}/{folder}/', payload=payload)
        collection = 'images/media' if media == 'image' else '(?:downloads|file)'
        match = re.search(r'\buri=(content://media/(?:external|external_primary)/' + collection + r'/\d+)', result)
        if not match:
            raise RuntimeError(f'cannot identify created URI: {result}')
        uri = match.group(1)
        uris.append((uri, media))
        try:
            run_case(f'mediastore_read_{media}', media_uri=uri, expected_payload=payload)
        except Exception:
            paths = [f'{expected_path}/{filename}']
            if unexpected_path:
                paths.append(f'{unexpected_path}/{filename}')
            evidence = dev.su('for f in ' + ' '.join(quote(p) for p in paths) + '; do if [ -f "$f" ]; then stat -c "file=%n size=%s owner=%u:%g mode=%a" "$f"; else echo "missing=$f"; fi; done; '
                              + 'content query --uri ' + quote(uri) + ' --projection _id:_data:_size:is_pending:owner_package_name 2>&1 || true; '
                              + 'tail -n 500 ' + quote(module + '/logs/running.log') + ' | grep -E '
                              + quote('me[.]fakerqu[.]test[.]storageredirect|身份查询限流|fuse host session|media provider generation') + ' | tail -n 25 || true')
            print('read failure evidence:\n' + evidence, flush=True)
            raise
        run_case(f'mediastore_write_{media}', media_uri=uri, payload=modified, expected_payload=modified)
        run_case(f'mediastore_read_{media}', media_uri=uri, expected_payload=modified)
        expected = f'{expected_path}/{filename}'
        verdict = dev.su(f'if [ -f {quote(expected)} ]; then printf target=present; else printf target=missing; fi; '
                         + (f' if [ -e {quote(unexpected_path + "/" + filename)} ]; then printf " source=present"; else printf " source=absent"; fi' if unexpected_path else ''))
        print(f'{kind} placement: {verdict.strip()}', flush=True)
        if 'target=present' not in verdict or (unexpected_path and 'source=absent' not in verdict):
            # Keep the evidence focused on this disposable package and the provider.
            evidence = dev.su(
                f'p=$(pidof {quote(package)}); echo "test_pid=$p"; '
                f'for id in $p; do grep -E {quote("/storage/emulated|/Android/media/" + package)} /proc/$id/mountinfo || true; done; '
                f'grep -F {quote(package + ":")} {quote(module + "/config/system_writer_uids.list")} || true; '
                f'cat {quote(module + "/logs/.media_hook_install_state")} 2>/dev/null || true; '
                f'tail -n 500 {quote(module + "/logs/running.log")} | grep -E {quote("me[.]fakerqu[.]test[.]storageredirect|fuse fix installed|media provider generation")} | tail -n 35 || true'
            )
            print('placement failure evidence:\n' + evidence, flush=True)
        run_case(f'mediastore_delete_{media}', media_uri=uri)
        uris.remove((uri, media))
        return verdict
    try:
        # HyperOS 可在 CE 存储和 MediaProvider 挂载完成之前设置 boot_completed。
        # 在任何安装或写入之前等用户 0 的后端和系统视图真实可用。
        deadline = time.monotonic() + 120
        while True:
            try:
                dev.su('test "$(getprop sys.boot_completed)" = 1 && test -d /data/media/0/Pictures && test -d /data/media/0/Download && test -d /proc/1/root/mnt/user/0/emulated/0/Android', timeout=10)
                break
            except Exception:
                if time.monotonic() >= deadline:
                    raise RuntimeError('device storage did not become ready')
                time.sleep(1)
        users = re.findall(r'UserInfo\{(\d+):', dev.adb('shell', 'cmd user list'))
        if not users:
            raise RuntimeError('could not enumerate device users')
        for user in users:
            if dev.adb('shell', f'cmd package list packages --user {user} -u {package}').strip():
                raise RuntimeError(f'test package already exists for user {user}')
        existing_data = [f'/data/{base}/{user}/{package}' for user in users for base in ('user', 'user_de')]
        existing_data += [f'/data/media/{user}/Android/{kind}/{package}' for user in users for kind in ('data', 'media', 'obb')]
        dev.su(' && '.join(f'test ! -e {quote(p)} && test ! -L {quote(p)}' for p in [config, *directories, *existing_data]))
        dev.adb('install', str(args.apk), timeout=90)
        installed = True
        dev.adb('shell', f'cmd appops set --user 0 {package} MANAGE_EXTERNAL_STORAGE allow')
        created_directories = True
        dev.su('mkdir ' + ' '.join(quote(p) for p in directories) + ' && chmod 777 ' + ' '.join(quote(p) for p in directories))
        if not args.sandbox_only and not args.own_only and not args.legacy_sandbox:
            dev.adb('shell', f'am start -W -n {package}/.MainActivity')
            remember_pid()
            time.sleep(2)
            print('CONTROL START', flush=True)
            create_and_exercise('control', control, names[0], directories[0])
            dev.adb('shell', f'am force-stop {package}')
            data = {'users': {'0': {'enabled': True, 'mapping_mode_only': True, 'path_mappings': {f'Pictures/{source}': f'Pictures/{target}', f'Download/{download_source}': f'Download/{download_target}'}}}}
            created_config = True
            dev.write(config, json.dumps(data))
            dev.adb('shell', f'am start -W -n {package}/.MainActivity')
            remember_pid()
            time.sleep(3)
            print('MAPPING START', flush=True)
            placement = create_and_exercise('mapped', source, names[1], directories[2], directories[1])
            if 'target=present' not in placement or 'source=absent' not in placement:
                raise RuntimeError('mapped MediaStore placement was incorrect')
            placement = create_and_exercise('mapped-download', download_source, download_names[0], directories[5], directories[4], media='download')
            if 'target=present' not in placement or 'source=absent' not in placement:
                raise RuntimeError('mapped download placement was incorrect')
        print('SANDBOX START', flush=True)
        dev.adb('shell', f'am force-stop {package}')
        legacy_file = f'legacy-{token}.txt'
        if args.legacy_sandbox:
            app_uid_text = dev.adb('shell', f'cmd package list packages --user 0 -U {package}')
            match = re.search(r'\buid:(\d+)\b', app_uid_text)
            if not match:
                raise RuntimeError('could not identify test app UID')
            legacy_root = f'/data/media/0/Android/data/{package}/sdcard'
            legacy_dir = f'{legacy_root}/Android/media/{package}'
            legacy_path = legacy_dir + '/' + legacy_file
            chain = [legacy_root, legacy_root + '/Android', legacy_root + '/Android/media', legacy_dir]
            dev.su(f'mkdir -p {quote(legacy_dir)} && chown {match.group(1)}:{match.group(1)} ' + ' '.join(quote(p) for p in chain) + ' && chmod 770 ' + ' '.join(quote(p) for p in chain) + f' && printf %s {quote("legacy-" + token)} > {quote(legacy_path)} && chown {match.group(1)}:{match.group(1)} {quote(legacy_path)} && chmod 660 {quote(legacy_path)}')
        created_config = True
        dev.write(config, json.dumps({'users': {'0': {'enabled': True}}}))
        if args.simulate_uid_gap:
            cache = f'{module}/config/system_writer_uids.list'
            deadline = time.monotonic() + 45
            while True:
                if dev.su(f'grep -F -q {quote(package + ":")} {quote(cache)} && echo yes || echo no').strip() == 'yes':
                    break
                if time.monotonic() >= deadline:
                    raise RuntimeError('test UID never appeared in cache')
                time.sleep(1)
            # 等待安装的延迟广播与配置监听处理完，随后只移除本测试包的缓存行。
            time.sleep(5)
            temporary = cache + '.codex-' + token
            dev.su(f'test ! -e {quote(temporary)} && awk -F: -v p={quote(package)} \'$1 != p\' {quote(cache)} > {quote(temporary)} && chmod 644 {quote(temporary)} && mv {quote(temporary)} {quote(cache)}')
        dev.adb('shell', f'am start -W -n {package}/.MainActivity')
        remember_pid()
        time.sleep(3)
        if args.simulate_uid_gap:
            print('UID cache after launch: ' + dev.su(f'grep -F {quote(package + ":")} {quote(cache)} || echo absent').strip(), flush=True)
        sandbox_path = f'/data/media/0/Android/data/{package}/sdcard/Pictures/{sandbox}'
        if not args.own_only and not args.legacy_sandbox:
            placement = create_and_exercise('sandbox', sandbox, names[2], sandbox_path, directories[3])
            if 'target=present' not in placement or 'source=absent' not in placement:
                raise RuntimeError('sandbox MediaStore placement was incorrect')
            sandbox_download = f'/data/media/0/Android/data/{package}/sdcard/Download/{download_source}'
            placement = create_and_exercise('sandbox-download', download_source, download_names[1], sandbox_download, directories[4], media='download')
            if 'target=present' not in placement or 'source=absent' not in placement:
                raise RuntimeError('sandbox download placement was incorrect')
        if args.legacy_sandbox:
            visible = f'/storage/emulated/0/Android/media/{package}/{legacy_file}'
            try:
                run_case('file_read', file_path=visible, expected_payload=f'legacy-{token}')
            except Exception:
                parents = [f'/data/media/0/Android/data/{package}', f'/data/media/0/Android/data/{package}/sdcard', legacy_dir, legacy_path, f'/data/media/0/Android/media/{package}']
                evidence = dev.su('ls -ldZ ' + ' '.join(quote(p) for p in parents) + ' 2>&1; p=$(pidof ' + package + '); grep -F ' + quote('/Android/media/' + package) + ' /proc/$p/mountinfo || true')
                print('legacy-media evidence:\n' + evidence, flush=True)
                raise
            dev.su(f'test -f {quote(legacy_dir + "/" + legacy_file)} && test ! -e {quote("/data/media/0/Android/media/" + package)}')
            print('PASS: existing sandbox media remains visible', flush=True)
        elif not args.media_only:
            own_dir = f'/storage/emulated/0/Android/media/{package}'
            own_file = f'codex-own-{token}.txt'
            run_case('file_mkdir', file_dir=own_dir)
            run_case('file_write', file_path=f'{own_dir}/{own_file}', payload=f'own-{token}', expected_payload=f'own-{token}')
            real_own = f'/data/media/0/Android/media/{package}/{own_file}'
            sandbox_own = f'/data/media/0/Android/data/{package}/sdcard/Android/media/{package}/{own_file}'
            evidence = dev.su(f'for f in {quote(real_own)} {quote(sandbox_own)}; do if [ -f "$f" ]; then printf "present %s " "$f"; cat "$f"; echo; else echo "absent $f"; fi; done; '
                              f'p=$(pidof {package}); grep -E {quote("/storage/emulated|/Android/media/" + package)} /proc/$p/mountinfo | tail -n 14 || true')
            print('own-media evidence:\n' + evidence, flush=True)
            dev.su(f'test -f {quote(real_own)} && test "$(cat {quote(real_own)})" = {quote("own-" + token)} && test ! -e {quote(sandbox_own)}')
            print('PASS: app-private media uses the system view', flush=True)
    finally:
        if installed:
            # ADB 在开机和 USB 重连期间可能短暂离线；清理前先等待设备回来。
            deadline = time.monotonic() + 45
            while True:
                try:
                    if dev.adb('get-state', timeout=5).strip() == 'device':
                        break
                except Exception:
                    pass
                if time.monotonic() >= deadline:
                    cleanup_errors.append('device did not reconnect for cleanup')
                    break
                time.sleep(1)
        for uri, media in list(uris):
            try:
                run_case(f'mediastore_delete_{media}', media_uri=uri)
                uris.remove((uri, media))
            except Exception as exc:
                print(f'cleanup app delete failed uri={uri}: {exc}', flush=True)
                try:
                    dev.su('content delete --uri ' + quote(uri))
                except Exception as exc2:
                    cleanup_errors.append(f'media URI {uri}: {exc2}')
        if installed:
            for name, collection in sorted(attempted_media):
                try:
                    where = f"_display_name='{name}' AND owner_package_name='{package}'"
                    dev.su(f'content delete --uri content://media/external/{collection} --where {quote(where)} >/dev/null 2>&1')
                except Exception as exc:
                    cleanup_errors.append(f'media rows {name}: {exc}')
        if installed:
            try:
                dev.adb('shell', f'am force-stop {package}')
            except Exception as exc:
                cleanup_errors.append(f'force-stop: {exc}')
        if created_config:
            try:
                dev.su(f'test ! -e {quote(config)} || rm {quote(config)}')
            except Exception as exc:
                cleanup_errors.append(f'config: {exc}')
        if installed:
            try:
                if dev.adb('shell', f'pm path {package} || true').strip():
                    dev.adb('uninstall', package, timeout=90)
            except Exception as exc:
                cleanup_errors.append(f'uninstall: {exc}')
        if installed or created_directories:
            try:
                dev.su('for d in ' + ' '.join(quote(p) for p in [*directories, *appdirs]) + '; do if [ -d "$d" ] && [ ! -L "$d" ]; then rm -r "$d"; fi; done')
            except Exception as exc:
                cleanup_errors.append(f'test directories: {exc}')
        for pid in sorted(test_pids):
            try:
                paths = [f'{module}/tmp/mount_state/identity/{package}_{pid}.identity', f'{module}/tmp/mount_state/{package}_{pid}.state', f'{module}/tmp/mount_intent/{package}_{pid}.intent']
                dev.su(f'test ! -e /proc/{pid} || exit 1; for f in ' + ' '.join(quote(p) for p in paths) + '; do [ ! -e "$f" ] || rm "$f"; done')
            except Exception as exc:
                cleanup_errors.append(f'mount state for {pid}: {exc}')
        print('CLEANUP ' + ('OK' if not cleanup_errors else '; '.join(cleanup_errors)), flush=True)
        if cleanup_errors:
            raise RuntimeError('cleanup failed: ' + '; '.join(cleanup_errors))
