import base64, json, os, shutil, stat, sys, tempfile

try:
    request = json.load(sys.stdin)
    op = request['op']
    path = os.path.abspath(os.path.expanduser(request['path'] or '~'))
    if op == 'list':
        entries = []
        with os.scandir(path) as scan:
            for entry in scan:
                entries.append({'name': entry.name, 'directory': entry.is_dir()})
        entries.sort(key=lambda e: (not e['directory'], e['name'].lower()))
        result = {'path': path, 'entries': entries}
    elif op == 'read':
        with open(path, 'rb') as f:
            content = f.read(2 * 1024 * 1024 + 1)
        if len(content) > 2 * 1024 * 1024:
            raise ValueError('File exceeds the 2 MiB editor limit')
        text = content.decode('utf-8')
        if '\0' in text:
            raise ValueError('Binary files cannot be edited')
        result = {'path': path, 'text': base64.b64encode(content).decode('ascii')}
    elif op == 'save':
        if os.path.islink(path):
            raise ValueError('Saving through a symbolic link is not supported')
        info = os.stat(path)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError('Only regular files can be saved')
        if info.st_nlink > 1:
            raise ValueError('Cannot safely replace a file with multiple hard links')
        if hasattr(os, 'geteuid') and os.geteuid() not in (0, info.st_uid):
            raise ValueError('Cannot safely replace a file owned by another user')
        with open(path, 'rb') as f:
            old = f.read(2 * 1024 * 1024 + 1)
        if old != request['original'].encode('utf-8'):
            raise ValueError('File changed on the server. Reload before saving.')
        data = request['text'].encode('utf-8')
        if len(data) > 2 * 1024 * 1024:
            raise ValueError('File exceeds the 2 MiB editor limit')
        fd, temp = tempfile.mkstemp(prefix='.mitm-edit-', dir=os.path.dirname(path))
        try:
            with os.fdopen(fd, 'wb') as f:
                f.write(data)
                os.fchown(f.fileno(), info.st_uid, info.st_gid)
                os.fchmod(f.fileno(), stat.S_IMODE(info.st_mode))
            shutil.copystat(path, temp)
            os.utime(temp, None)
            os.replace(temp, path)
        finally:
            if os.path.exists(temp):
                os.unlink(temp)
        result = {'path': path}
    elif op in ('create', 'mkdir'):
        if op == 'create':
            with open(path, 'xb'):
                pass
        else:
            os.mkdir(path)
        result = {'path': path}
    elif op in ('copy', 'move'):
        dest = os.path.abspath(os.path.expanduser(request['dest']))
        if os.path.lexists(dest):
            raise ValueError('Destination already exists')
        if os.path.isdir(path) and not os.path.islink(path):
            source = os.path.realpath(path)
            if os.path.commonpath((source, os.path.realpath(dest))) == source:
                raise ValueError('Cannot copy or move a directory inside itself')
        if op == 'move':
            shutil.move(path, dest)
        elif os.path.isdir(path) and not os.path.islink(path):
            shutil.copytree(path, dest, symlinks=True)
        else:
            shutil.copy2(path, dest, follow_symlinks=False)
        result = {'path': dest}
    elif op == 'delete':
        if path == os.path.abspath(os.sep):
            raise ValueError('Cannot delete the root directory')
        if os.path.isdir(path) and not os.path.islink(path):
            shutil.rmtree(path)
        else:
            os.unlink(path)
        result = {'path': path}
    print(json.dumps(result, ensure_ascii=True))
except Exception as e:
    print(json.dumps({'error': str(e)}, ensure_ascii=True))
