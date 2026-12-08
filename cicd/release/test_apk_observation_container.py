"""Synthetic trust-boundary controls only; never real source-build admission."""
import copy,hashlib,json,os,shutil,stat,subprocess,sys,tempfile,unittest
from pathlib import Path
from unittest.mock import patch
from apk_contract import DRIVE_CLIENT_ID_ENV,RM1_BINARY,RM1_PROFILE,canonical,Refusal
from test_apk_contract import PUBLIC_TEST_ID,specimen
if sys.platform=='linux':
 import apk_generate,apk_observe

@unittest.skipUnless(sys.platform=='linux' and Path('/tool/apk').is_file(),'Requires explicit offline pinned-tool fixture container')
class PublicObservation(unittest.TestCase):
 def test_disposed_generation_key_external_pin_and_immutable_files(self):
  # All executable bytes and build observations here are visibly synthetic.
  # The source-build entry point is never invoked or bypassed in a deliverable.
  with tempfile.TemporaryDirectory(dir='/tmp') as directory:
   root=Path(directory);inputs=root/'inputs';inputs.mkdir();artifacts=root/'artifacts';artifacts.mkdir();observations=root/'observations';observations.mkdir()
   builds={}
   for arch in ['armv7','aarch64']:
    source=inputs/arch;source.mkdir();value=specimen()
    if arch=='aarch64':value['target'].update(rust_target='aarch64-unknown-linux-gnu',apk_arch='aarch64',abi='gnu-aarch64',elf_class=64,elf_machine='AArch64',interpreter='/lib/ld-linux-aarch64.so.1')
    data=('synthetic trust control '+arch+'\n').encode()
    value['binary'].update(bytes=len(data),sha256=hashlib.sha256(data).hexdigest())
    (source/'reader-buddy').write_bytes(data);(source/'LICENSE').write_bytes(b'synthetic signature-control license\n');(source/'build.json').write_bytes(canonical(value));builds[arch]=value
   (inputs/'input-set.json').write_text(json.dumps(dict(pkgrel=2,source_license='GPL-3.0-only',targets=['armv7','aarch64'])))
   with patch.object(apk_generate,'INPUT',inputs),patch.object(apk_generate,'OUTPUT',artifacts):control=apk_generate.generate()
   pin=control['fixture_public_key_spki_sha256']
   self.assertFalse(list(root.rglob('*.pem')),'private generation key escaped volatile temporary root')
   control['regenerated_index_readback']='deliberately invalid generation readback'
   (observations/'generated-control.json').write_text(json.dumps(control))
   # The observer is a distinct call with only public artifact/control inputs.
   actual=Path
   def mapped(value):
    return {'/artifacts':artifacts,'/inputs':inputs,'/observations/generated-control.json':observations/'generated-control.json'}.get(value,actual(value))
   with patch.object(apk_observe,'Path',side_effect=mapped):
    result=apk_observe.observe(pin);self.assertEqual(result['status'],'public-key-only-observed')
    self.assertEqual(result['eligibility'],'not-qualified')
    self.assertIsNone(result['resident_package'])
    with self.assertRaisesRegex(Refusal,'pin'):apk_observe.observe('0'*64)
    package=artifacts/'remarkable-buddies-1.2.3-r2.armv7.apk';raw=package.read_bytes();package.write_bytes(raw[:-1])
    with self.assertRaisesRegex(Refusal,'immutable generation'):apk_observe.observe(pin)

 def test_rm1_maintenance_package_has_exact_payload_and_solver_target(self):
  with tempfile.TemporaryDirectory(dir='/tmp') as directory:
   root=Path(directory)
   inputs=root/'inputs';source=inputs/'armv7';source.mkdir(parents=True)
   artifacts=root/'artifacts';artifacts.mkdir()
   control_path=root/'generated-control.json'
   build=specimen()
   build['build']['profile']=RM1_PROFILE
   build['build']['environment'][DRIVE_CLIENT_ID_ENV]=PUBLIC_TEST_ID
   binary=b'synthetic ARMv7 maintenance fixture\0'+PUBLIC_TEST_ID.encode()
   build['binary'].update(path=RM1_BINARY,bytes=len(binary),sha256=hashlib.sha256(binary).hexdigest())
   (source/'reader-buddy').write_bytes(binary)
   (source/'LICENSE').write_text('synthetic fixture license\n')
   (source/'build.json').write_bytes(canonical(build))
   (inputs/'input-set.json').write_text(json.dumps(dict(pkgrel=0,source_license='GPL-3.0-only',targets=['armv7'])))

   with patch.object(apk_generate,'INPUT',inputs),patch.object(apk_generate,'OUTPUT',artifacts):
    control=apk_generate.generate()
   control_path.write_text(json.dumps(control))
   actual=Path
   def mapped(value):
    return {'/artifacts':artifacts,'/inputs':inputs,'/observations/generated-control.json':control_path}.get(value,actual(value))
   with patch.object(apk_observe,'Path',side_effect=mapped):
    result=apk_observe.observe(control['fixture_public_key_spki_sha256'])
   self.assertEqual(result['eligibility'],'not-qualified')
   self.assertEqual(result['maintenance_package']['path'],'/'+RM1_BINARY)
   self.assertIsNone(result['resident_package'])
   parent=Path(RM1_BINARY).parent
   self.assertEqual(set(control['packages']['armv7']['payload']),{RM1_BINARY,str(parent/'LICENSE'),str(parent/'build.json')})
   package=artifacts/'remarkable-buddies-1.2.3-r0.armv7.apk'
   self.assertEqual(set(p.name for p in artifacts.iterdir()),{package.name,'buddy-index.adb','fixture.pub'})
   self.assert_no_install_on_mismatched_target(root,package,artifacts/'fixture.pub')

 def assert_no_install_on_mismatched_target(self,root,package,public):
  packages=root/'target-packages';packages.mkdir()
  key=root/'target-key.pem'
  subprocess.run(['openssl','genrsa','-out',str(key),'2048'],check=True,capture_output=True)
  target_public=root/'target.pub'
  subprocess.run(['openssl','rsa','-in',str(key),'-pubout','-out',str(target_public)],check=True,capture_output=True)
  tool=['/tool/apk','--no-network','--no-logfile']
  for name,version in [('rm1','1.0.0-r0'),('rm2','1.0.0-r0'),('remarkable-os','3.29.1.0-r0'),('remarkable-os','3.29.2.1-r0')]:
   path=packages/f'{name}-{version}.noarch.apk'
   subprocess.run(tool+['mkpkg','--compat','3.0.0_pre3','--sign-key',str(key),'--output',str(path),
                       '--info',f'name:{name}','--info',f'version:{version}','--info','arch:noarch'],
                  check=True,capture_output=True)
  cases=[('armv7','rm1','3.29.1.0',True),('armv7','rm2','3.29.1.0',False),
         ('armv7','rm1','3.29.2.1',False),('aarch64','rm1','3.29.1.0',False)]
  for arch,model,version,valid in cases:
   with self.subTest(arch=arch,model=model,version=version),tempfile.TemporaryDirectory(dir=root) as directory:
    db=Path(directory);payload=db/'payload';payload.mkdir()
    database=db/'lib/apk/db';database.mkdir(parents=True)
    (database/'installed').touch()
    config=db/'etc/apk';config.mkdir(parents=True)
    (config/'world').touch()
    (db/'var/cache/apk').mkdir(parents=True)
    keys=db/'keys';keys.mkdir();shutil.copyfile(public,keys/public.name)
    shutil.copyfile(target_public,keys/target_public.name)
    repositories=db/'repositories';repositories.write_text('')
    local=db/'target';local.mkdir()
    files=[f'{model}-1.0.0-r0.noarch.apk',f'remarkable-os-{version}-r0.noarch.apk']
    for name in files:shutil.copyfile(packages/name,local/name)
    index=local/'target-index.adb'
    configured=tool+['--root',str(db),'--install-root',str(payload),'--keys-dir','keys']
    indexed=subprocess.run(configured+['mkndx','--sign-key',str(key),'--output',str(index),
                                      '--pkgname-spec','${name}-${version}.${arch}.apk',
                                      *[str(local/name) for name in files]],
                           capture_output=True,text=True,timeout=15)
    self.assertEqual(indexed.returncode,0,indexed.stdout+indexed.stderr)
    argv=configured+[
               '--repositories-file',str(repositories),'--repository',str(index),
               '--repository',str(package.parent/'buddy-index.adb'),
               '--arch',arch,'add','--simulate','--initdb','remarkable-buddies']
    result=subprocess.run(argv,capture_output=True,text=True,timeout=15)
    self.assertEqual(result.returncode==0,valid,result.stdout+result.stderr)
    self.assertFalse((payload/RM1_BINARY).exists(),'solver simulation installed a file')
    if valid:
     self.assert_local_install_and_remove(payload,database,argv)

 def assert_local_install_and_remove(self,payload,database,simulated_argv):
  home=payload/'home/root';home.parent.mkdir()
  home.mkdir(mode=0o700)
  sentinel=home/'preexisting';sentinel.write_text('keep\n')
  argv=[arg for arg in simulated_argv if arg!='--simulate']
  installed=subprocess.run(argv,capture_output=True,text=True,timeout=15)
  self.assertEqual(installed.returncode,0,installed.stdout+installed.stderr)
  deployed=payload/RM1_BINARY
  self.assertTrue(deployed.is_file())
  self.assertEqual(stat.S_IMODE(home.stat().st_mode),0o700)
  records=(database/'installed').read_text().split('\n\n')
  buddy=[record for record in records if 'P:remarkable-buddies' in record.splitlines()]
  self.assertEqual(len(buddy),1)
  fields=buddy[0].splitlines()
  self.assertIn('A:armv7',fields)
  dependency=next(line[2:] for line in fields if line.startswith('D:'))
  self.assertEqual(set(dependency.split()),{'rm1','remarkable-os=3.29.1.0-r0'})
  directory_index=fields.index('F:'+str(Path(RM1_BINARY).parent))
  owned=[]
  for field in fields[directory_index+1:]:
   if field.startswith('F:'):break
   if field.startswith('R:'):owned.append(field[2:])
  self.assertCountEqual(owned,['reader-buddy','LICENSE','build.json'])
  removed=subprocess.run(argv[:argv.index('add')]+['del','remarkable-buddies'],
                         capture_output=True,text=True,timeout=15)
  self.assertEqual(removed.returncode,0,removed.stdout+removed.stderr)
  self.assertFalse(deployed.exists())
  self.assertNotIn('P:remarkable-buddies\n',(database/'installed').read_text())
  self.assertEqual(stat.S_IMODE(home.stat().st_mode),0o700)
  self.assertEqual(sentinel.read_text(),'keep\n')

if __name__=='__main__':unittest.main()
