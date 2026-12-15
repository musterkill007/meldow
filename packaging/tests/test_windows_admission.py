"""Cross-language contract for the protected MSI authorization record."""
import json
from pathlib import Path
import re
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]


class WindowsAdmission(unittest.TestCase):
    def test_transaction_worker_location_is_not_msi_admission_authority(self):
        worker = (ROOT / 'crates/oink-winsvc/src/platform/update/worker.rs').read_text()
        common = (ROOT / 'crates/oink-winsvc/src/platform/update/mod.rs').read_text()
        maintenance = (ROOT / 'packaging/windows/Maintenance.h').read_text()
        # Real production relationship that previously disagreed: Rust uses
        # maintenance/transactions/<tx>/worker.exe, the CA expected maintenance/worker.exe.
        self.assertIn('.join("transactions")\n        .join(tx)', common)
        self.assertIn('let worker = directory.join("worker.exe");', worker)
        for removed in ('ID_COPIED_WORKER', 'worker_sha256', 'worker_pid', 'pending_sha256',
                        'DuplicateHandle', 'start_guard', 'nested_authorized'):
            self.assertNotIn(removed, maintenance)
        authorization = re.search(r'struct Authorization.*?\{(.*?)\n        }', worker, re.S).group(1)
        fields = set(re.findall(r'^\s*(\w+):', authorization, re.M))
        self.assertEqual(fields, {'schema', 'product_code', 'package_sha256',
                                 'remove_product_code', 'remove_package_sha256'})
        self.assertIn('admission::matches(record, code, hash, remove, remove_hash)', maintenance)

    def test_worker_and_post_stop_ca_cover_the_same_product_roles(self):
        identity = json.loads((ROOT / 'packaging/identity.json').read_text())
        worker = (ROOT / 'crates/oink-winsvc/src/platform/update/worker.rs').read_text()
        ca = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text()
        scan = worker[worker.index('fn product_processes('):worker.index('fn inherited_lock(')]
        binaries = {identity['binaries'][r] + '.exe' for r in ('ui', 'agent', 'service', 'crash_collector')}
        self.assertEqual(set(re.findall(r'"([\w.-]+\.exe)"', scan)), binaries)
        self.assertIn('{ID_UI, ID_AGENT, ID_SERVICE_EXE, ID_CRASH_COLLECTOR}', ca)
        preflight = ca[ca.index('UINT __stdcall CheckProtectedState('):ca.index('UINT __stdcall CleanupMaintenance(')]
        self.assertNotIn('clients_quiescent', preflight)
        package = (ROOT / 'packaging/windows/Package.wxs').read_text()
        self.assertIn('Action="CheckQuiescence" After="StopServices"', package)
        self.assertNotIn('MaintenanceGuard', package)

    def test_installation_owner_matches_the_service_and_update_receipt(self):
        identity = json.loads((ROOT / 'packaging/identity.json').read_text())
        win = identity['windows']
        svc = ROOT / 'crates/oink-winsvc/src/platform'
        native = (svc / 'mod.rs').read_text()
        prelogin = (svc / 'prelogin.rs').read_text()
        installer = (svc / 'update/msi.rs').read_text()
        receipt = json.loads((ROOT / 'packaging/tests/fixtures/windows-receipt.json').read_text())
        autostart = (ROOT / 'crates/oink-autostart/src/windows.rs').read_text()
        self.assertEqual(receipt['product'], identity['name'])
        self.assertEqual(receipt['upgrade_code'], win['upgrade_code'])
        self.assertIn(f'const UPGRADE: &str = "{win["upgrade_code"]}"', installer)
        self.assertIn(f'const PRODUCT_NAME: &str = "{identity["name"]}"', installer)
        self.assertIn(f'const SERVICE_NAME: &str = "{win["service_name"]}"', native)
        self.assertIn((win['registry_key'] + r'\Prelogin').lower(), native.lower())
        self.assertIn(f'path.join("{win["install_directory"]}")', (svc / 'security.rs').read_text())
        self.assertIn(f'const MACHINE_DIRECTORY: &str = "{identity["data_directory"]}"', prelogin)
        self.assertIn(f'const RUN_VALUE: &str = "{win["run_value"]}"', prelogin)
        self.assertIn(f'w!("{win["run_value"]}")', autostart)
        self.assertIn(f'"{identity["binaries"]["ui"]}.exe"', autostart)
        self.assertNotIn(identity['data_directory'].lower(), ('oink', 'meldow'))
        self.assertNotEqual(win['upgrade_code'].upper(), '4D39E4BE-6792-4CD6-B344-A5E95A270EA6')
        for role in ('ui', 'agent', 'service', 'update_worker', 'crash_collector'):
            binary = identity['binaries'][role] + '.exe'
            self.assertIn(binary, receipt['components'])
            self.assertIn('"' + binary + '"', installer)

    def test_permission_checks_match_the_installed_service_and_firewall_rules(self):
        identity = json.loads((ROOT / 'packaging/identity.json').read_text())
        package = ET.parse(ROOT / 'packaging/windows/Package.wxs')
        native = (ROOT / 'crates/oink-agent/src/windows_permissions/native.rs').read_text()
        self.assertIn(f'w!("{identity["windows"]["service_name"]}")', native)
        self.assertEqual(package.find('.//{*}ServiceInstall').get('Name'), '$(var.ServiceName)')
        numbers = {'tcp': 6, 'udp': 17}
        rules = package.findall('.//{*}FirewallException')
        self.assertEqual({rule.attrib['Protocol'] for rule in rules}, set(numbers))
        for rule in rules:
            name = rule.attrib['Name'].replace('$(var.ProductName)', identity['name'])
            self.assertIn(f'("{name}", {numbers[rule.attrib["Protocol"]]})', native)

    def test_microphone_progress_and_ownership_are_shared_only_by_this_installer_and_agent(self):
        identity = json.loads((ROOT / 'packaging/identity.json').read_text())
        win = identity['windows']
        plugin = ROOT / 'crates/oink-agent/src/microphone_plugin'
        query = (plugin / 'windows_query.rs').read_text().casefold()
        progress = (plugin / 'windows.rs').read_text()
        script = (ROOT / 'packaging/windows/Microphone.ps1').read_text()
        bootstrap = (ROOT / 'packaging/windows/MicrophoneBootstrap.ps1').read_text()
        key = win['registry_key'].casefold()
        self.assertIn(rf"'hklm:\{key}\microphone'", script.casefold())
        self.assertIn(f"createsubkey('{key}'", script.casefold())
        for leaf in ('Microphone', 'MicrophoneRestartRequired'):
            self.assertIn(f'r"{key}\\{leaf}"'.casefold(), query)
        progress_dir = identity['name'] + 'MicrophoneProgress'
        for writer in (script, bootstrap):
            self.assertIn("'" + progress_dir + "'", writer)
        self.assertIn('"' + progress_dir + '/status.json"', progress)
        self.assertIn(win['install_directory'] + r'\AudioPlugin\VBCABLE_Driver_Pack45.zip', script)
        self.assertIn(win['install_directory'] + '\\' + identity['binaries']['agent'] + '.exe', bootstrap)
