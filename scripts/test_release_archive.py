"""Keep source/configuration files out of user-facing downloads on every platform."""
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
import zipfile

from verify_release_package import extract


class ReleaseArchiveTests(unittest.TestCase):
    def archive(self, root, windows, names):
        path = root / ('release.zip' if windows else 'release.tar.gz')
        if windows:
            with zipfile.ZipFile(path, 'w') as output:
                for name in names:
                    output.writestr(name, b'fixture')
        else:
            with tarfile.open(path, 'w:gz') as output:
                for name in names:
                    entry = tarfile.TarInfo(name)
                    entry.size, entry.mode = 7, 0o755
                    output.addfile(entry, io.BytesIO(b'fixture'))
        return path

    def test_download_contract(self):
        for windows in (False, True):
            executable = 'tcpudp-http-tunnel.exe' if windows else 'tcpudp-http-tunnel'
            for names in ([executable], [executable, 'config/server.yml'],
                          [executable, 'src/main.rs'], [f'release/{executable}']):
                with self.subTest(windows=windows, names=names), tempfile.TemporaryDirectory() as temporary:
                    root = Path(temporary)
                    archive = self.archive(root, windows, names)
                    destination = root / 'extracted'
                    destination.mkdir()
                    if names == [executable]:
                        extract(archive, destination)
                        self.assertEqual([p.name for p in destination.iterdir()], [executable])
                        self.assertEqual((destination / executable).read_bytes(), b'fixture')
                    else:
                        with self.assertRaises(AssertionError):
                            extract(archive, destination)
                        self.assertEqual(list(destination.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
