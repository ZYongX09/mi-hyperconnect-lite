#!/usr/bin/env python3
"""Import PNG artwork from a local HyperConnect 2.0.6.644 installer. No JS or PE execution."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
from xml.etree import ElementTree as ET


INSTALLER = '5ae23842c02470c95a18ddbd507d606ce5bca9c61295637cc06174ab1358befa'
ASAR = '59a36382ed1e93bb3f4e6618bd3b23ed6f7920a9059da3b3e28ca90bbc6122a3'


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def import_system_icons(root, output):
    tray = root / 'resources/tray/tray-icon.png'
    if digest(tray) != '7ac53ea3d44d96b4a2fa7305553ef37377fb08502ad4f2d564aef47244af5695':
        raise ValueError('Unexpected tray artwork')
    shutil.copyfile(tray, output / 'tray.png')

    # These ICOs include lossless 256px PNG frames; no PE execution or icon converter needed.
    assets = root / 'resources/native-interconnect/win32/Assets'
    for source, target, expected in [
        ('smart_share', 'launcher', '46aaeebb42416ab40e45331c1c5261cf5b2bffc177e480365e95ab767266cd34'),
        ('midrop_logo', 'transfer', '3c10da864ff0f6138c6dbc8d6e630054a5db128298daf83c9da962307ed523c2'),
    ]:
        data = (assets / (source + '.ico')).read_bytes()
        reserved, kind, count = struct.unpack_from('<HHH', data)
        if reserved or kind != 1 or not 1 <= count <= 32:
            raise ValueError(f'Invalid icon header: {source}')
        for i in range(count):
            width, height, size, start = struct.unpack_from('<BB6xII', data, 6 + 16*i)
            if width == height == 0:
                png = data[start:start + size]
                if hashlib.sha256(png).hexdigest() == expected:
                    (output / (target + '.png')).write_bytes(png)
                    break
        else:
            raise ValueError(f'Missing expected 256px frame: {source}')


def read_assets(archive, output):
    _, header, _, length = struct.unpack('<IIII', archive.read(16))
    root = json.loads(archive.read(length))

    def member(path):
        entry = root
        for part in path.split('/'):
            entry = entry['files'][part]
        archive.seek(8 + header + int(entry['offset']))
        data = archive.read(entry['size'])
        if hashlib.sha256(data).hexdigest() != entry['integrity']['hash']:
            raise ValueError(f'Invalid ASAR image or bundle: {path}')
        return data

    def render(name, svg, width):
        subprocess.run(['rsvg-convert', '-w', str(width), '-o', output / (name + '.png')],
                       input=svg, check=True)

    for name, asset in [('phone', 'phone-De7zvpAb'), ('pad', 'pad-dawOLn_e'),
                        ('pc', 'pc-DzEcxzmn'), ('app', 'app-icon-PaXPetZM')]:
        (output / (name + '.png')).write_bytes(member('dist/assets/' + asset + '.png'))
    render('badge', member('assets/icons/midrop-badge.svg'), 64)
    render('intro', member('dist/assets/unauth-slide-transfer-D-F6NKSs.svg'), 840)

    # This build inlines the file art as SVGs consisting solely of groups and literal paths.
    text = member('dist/assets/index-Gip6Zao7.js').decode('utf-8')
    icons = text[text.index('const Oht=e=>'):text.index(',qht={word:')]
    names = ['excel', 'music', 'pdf', 'picture', 'ppt', 'txt', 'unknown', 'video', 'word', 'zip']
    chunks = icons.split('=e=>d.createElement("svg",')[1:]
    for name, chunk in zip(names, chunks, strict=True):
        svg = ET.Element('svg', xmlns='http://www.w3.org/2000/svg', viewBox='0 0 48 48',
                         width='48', height='48', fill='none')
        for raw in re.findall(r'createElement\("path",\{([^{}]+)\}', chunk):
            path = ET.SubElement(svg, 'path')
            for key, value in re.findall(r'(\w+):("[^"]*"|[.\d]+)', raw):
                if key in ('d', 'fill', 'stroke', 'strokeWidth', 'strokeLinecap',
                           'fillOpacity', 'fillRule', 'clipRule'):
                    attr = re.sub('[A-Z]', lambda m: '-' + m.group().lower(), key)
                    path.set(attr, value.strip('"'))
            if not path.get('d'):
                raise ValueError(f'Invalid SVG path: {name}')
        if not len(svg):
            raise ValueError(f'Missing artwork: {name}')
        render(name, ET.tostring(svg), 192)


def main():
    data = Path(os.environ.get('XDG_DATA_HOME') or Path.home() / '.local/share')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('installer', type=Path)
    parser.add_argument('--output', type=Path, default=data / 'mi-hyperconnect-lite/artwork/hc644')
    parser.add_argument('--add-missing', action='store_true',
                        help='Extend an existing local pack without replacing any files.')
    args = parser.parse_args()
    if args.output.is_symlink() or (args.output.exists() and not (args.add_missing and args.output.is_dir())):
        parser.error('Choose an unused directory or --add-missing for an existing pack.')
    if digest(args.installer) != INSTALLER:
        parser.error('Expected the supported x64 2.0.6.644 installer, not another build.')
    os.umask(0o077)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as tmp:
        root = Path(tmp)
        assets = 'resources/native-interconnect/win32/Assets/'
        subprocess.run(['7z', 'x', '-mmt=1', '-bso0', '--', args.installer.resolve(),
                        'resources/app.asar', 'resources/tray/tray-icon.png',
                        assets + 'smart_share.ico', assets + 'midrop_logo.ico'],
                       cwd=root, check=True)
        archive = root / 'resources/app.asar'
        if digest(archive) != ASAR:
            parser.error('Unexpected ASAR content.')
        art = root / 'art'
        art.mkdir()
        import_system_icons(root, art)
        with archive.open('rb') as stream:
            read_assets(stream, art)
        args.output.mkdir(exist_ok=args.add_missing)
        added = 0
        for image in art.glob('*.png'):
            try:
                os.link(image, args.output / image.name)
            except FileExistsError:
                if not args.add_missing:
                    raise
            else:
                added += 1
    print(f'Added {added} images in {args.output}')


if __name__ == '__main__':
    main()
