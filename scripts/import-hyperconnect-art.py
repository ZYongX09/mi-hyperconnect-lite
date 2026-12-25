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
    args = parser.parse_args()
    if args.output.exists():
        parser.error('Output already exists; choose an unused directory.')
    if digest(args.installer) != INSTALLER:
        parser.error('Expected the supported x64 2.0.6.644 installer, not another build.')
    os.umask(0o077)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as tmp:
        root = Path(tmp)
        archive = root / 'app.asar'
        with archive.open('xb') as out:
            subprocess.run(['7z', 'x', '-mmt=1', '-so', '--', args.installer.resolve(),
                            'resources/app.asar'], stdout=out, check=True)
        if digest(archive) != ASAR:
            parser.error('Unexpected ASAR content.')
        art = root / 'art'
        art.mkdir()
        with archive.open('rb') as stream:
            read_assets(stream, art)
        args.output.mkdir()
        for image in art.glob('*.png'):
            shutil.move(image, args.output / image.name)
    print(f'Installed local artwork in {args.output}')


if __name__ == '__main__':
    main()
