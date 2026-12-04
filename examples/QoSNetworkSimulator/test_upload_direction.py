# SPDX-FileCopyrightText: Copyright 2026 LG Electronics Inc.
# SPDX-License-Identifier: Apache-2.0
import unittest
from pathlib import Path
import simulator_config
import workload_artifacts


class UploadDirectionTest(unittest.TestCase):
    def build(self, direction):
        config = simulator_config.defaults()
        config['direction'] = direction
        if direction == 'upload':
            for app in config['applications']:
                app['name'] = simulator_config.NAMES['upload'][app['stream']]
        return workload_artifacts.build('12345678-1234-1234-1234-123456789abc', Path('/tmp'), 300, 1_000_000, 'HPC', config=config)

    def test_default_direction_and_validation(self):
        self.assertEqual(simulator_config.defaults()['direction'], 'download')
        legacy = simulator_config.defaults(); legacy.pop('direction')
        self.assertEqual(simulator_config.validate(legacy)['direction'], 'download')
        bad = simulator_config.defaults(); bad['direction'] = 'both'
        with self.assertRaises(ValueError):
            simulator_config.validate(bad)

    def test_upload_makes_vehicle_sender_the_pullpiri_model(self):
        models = [a for a in self.build('upload') if 'network' in a]
        self.assertEqual(len(models), 4)
        for artifact in models:
            annotations = artifact['model']['metadata']['annotations']
            self.assertEqual((annotations['io.pullpiri.branch'], annotations['io.pullpiri.role']), ('qos', 'send'))
            qos = artifact['package']['spec']['models'][0]['wanQoS']
            self.assertIn('uplink', qos)
            args = artifact['model']['spec']['containers'][0]['args']
            self.assertEqual(args[args.index('--host') + 1], '10.253.2.1')
            self.assertIn('--wait-route-via', args)
        deadline = next(a for a in models if a['model']['metadata']['annotations']['io.pullpiri.stream'] == 'deadline')
        self.assertEqual(deadline['package']['spec']['models'][0]['wanQoS']['uplink']['uploadTargetBytes'], 500_000_000)
        self.assertIn('ADDataUpload', [a['model']['metadata']['annotations']['io.pullpiri.application-name'] for a in models])

    def test_download_keeps_receiver_models(self):
        models = [a for a in self.build('download') if 'network' in a]
        self.assertEqual({a['model']['metadata']['annotations']['io.pullpiri.role'] for a in models}, {'receive'})
        self.assertNotIn('uplink', models[0]['package']['spec']['models'][0]['wanQoS'])


if __name__ == '__main__':
    unittest.main()
