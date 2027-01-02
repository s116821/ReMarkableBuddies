"""Synthetic parser controls, never executable/source-build qualification."""
import copy,json,unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from apk_contract import (DRIVE_CLIENT_ID_ENV,RM1_BINARY,RM1_PROFILE,RM2_BINARY,RM2_FEATURE,RM2_PROFILE,RM2_SDK_SHA,
                          RM2_QT_TAG,RM2_SDK_RELEASES,SDK_REPOSITORY,canonical,dependencies,parse_build,rm2_tools,tags,verify_tags,
                          Refusal,REPOSITORY)

PUBLIC_TEST_ID='synthetic-release-check.apps.googleusercontent.com'

def specimen():
 return dict(schema=1,evidence='developer-source-build',eligibility='not-qualified',
  source=dict(repository=REPOSITORY,tag='v1.2.3',sha='1'*40,epoch=1),
  target=dict(rust_target='armv7-unknown-linux-gnueabihf',apk_arch='armv7',abi='gnu-arm-eabihf',elf_class=32,elf_machine='ARM',elf_endian='little',interpreter='/lib/ld-linux-armhf.so.3'),
  sdk=None,cargo=dict(lock_sha256='2'*64,metadata_identity_sha256='3'*64,features=[]),
  toolchain=dict(rustc_release='1.98.1',rustc_commit=None,rustc_host='x86_64-pc-windows-msvc',cross_version='cross test',cross_binary_sha256='4'*64,image_digest='sha256:'+'5'*64,build_configuration_sha256='6'*64),
  build=dict(argv=['cross','run'],environment={key:'' for key in ['RUSTFLAGS','CFLAGS','CXXFLAGS','CPPFLAGS','LDFLAGS']},profile='legacy-no-sdk',source_build_helper_sha256='7'*64),
  binary=dict(path='usr/bin/reader-buddy',sha256='8'*64,bytes=1,mode=493))

def resident_specimen():
    data = specimen()
    data['sdk'] = dict(ref_kind='commit-pinned', repository=SDK_REPOSITORY,
                       sha=RM2_SDK_SHA, tag=None, manifest_sha256='a'*64)
    data['cargo']['features'] = [RM2_FEATURE]
    data['build']['profile'] = RM2_PROFILE
    data['build']['argv'] += ['--features', RM2_FEATURE]
    data['binary']['path'] = RM2_BINARY
    return data

class Serialization(unittest.TestCase):
 def test_exact_roundtrip(self):
  value=specimen();self.assertEqual(parse_build(canonical(value)),value)
 def test_public_client_id_is_the_only_optional_environment_field(self):
  value=specimen()
  environment=value['build']['environment']
  environment[DRIVE_CLIENT_ID_ENV]=PUBLIC_TEST_ID
  self.assertEqual(parse_build(canonical(value)),value)
  self.assertEqual(tags(value,0),tags(specimen(),0))
  for invalid in ['', ' '+PUBLIC_TEST_ID, 'looks-like-a-secret', 'x'*256+PUBLIC_TEST_ID]:
   environment[DRIVE_CLIENT_ID_ENV]=invalid
   with self.subTest(invalid=invalid),self.assertRaisesRegex(Refusal,'invalid public Google Desktop client ID'):
    canonical(value)
  del environment[DRIVE_CLIENT_ID_ENV]
  environment['OTHER_INPUT']='unexpected'
  with self.assertRaisesRegex(Refusal,'exact object members'):
   canonical(value)
 def test_noncanonical_and_duplicate(self):
  raw=canonical(specimen())
  for changed in [raw.replace(b'"schema":1',b'"schema":1,"schema":1'),raw.replace(b'"schema":1',b'"schema":1.0'),raw.replace(b'\n',b'\r\n'),b' '+raw]:
   with self.subTest(changed=changed[-20:]),self.assertRaises(Refusal):parse_build(changed)
 def test_rm1_profile_requires_public_registration_and_ordinary_armv7(self):
  value=specimen()
  value['build']['profile']=RM1_PROFILE
  value['binary']['path']=RM1_BINARY
  with self.assertRaisesRegex(Refusal,'public Drive client ID'):
   canonical(value)
  value['build']['environment'][DRIVE_CLIENT_ID_ENV]=PUBLIC_TEST_ID
  self.assertEqual(parse_build(canonical(value)),value)
  self.assertEqual(dependencies(value),['remarkable-os=3.29.1.0-r0','rm1'])
  self.assertIn('remarkable-buddies:device=rm1',tags(value,0))
  value['cargo']['features']=[RM2_FEATURE]
  with self.assertRaisesRegex(Refusal,'resident Cargo'):
   canonical(value)
 def test_contradictions(self):
  for path,value in [('epoch',True),('tag','v01.2.3')]:
   data=specimen();data['source'][path]=value
   with self.assertRaises(Refusal):canonical(data)
  data=specimen();data['target']['abi']='gnu-aarch64'
  with self.assertRaises(Refusal):canonical(data)
 def test_tag_duplicate_unknown_and_order(self):
  data=specimen();actual=tags(data,2);self.assertEqual(len(actual),12)
  for changed in [actual+[actual[0]],actual+['remarkable-buddies:unknown=1'],list(reversed(actual))]:
   with self.assertRaises(Refusal):verify_tags(changed,data,2)
 def test_sdk_variants(self):
  data=specimen();data['sdk']=dict(ref_kind='commit-pinned',repository='https://github.com/s116821/ReMarkableOpenSDK',sha='9'*40,tag=None,manifest_sha256='a'*64)
  data['build']['profile']='unqualified-development';self.assertEqual(len(tags(data,0)),14)
  data['sdk'].update(ref_kind='tagged-git',tag='v1.0.0');self.assertEqual(len(tags(data,0)),15)
  data['sdk']['tag']=None
  with self.assertRaises(Refusal):canonical(data)

 def test_resident_requires_the_approved_target_feature_and_bundle_identity(self):
  data=resident_specimen()
  self.assertEqual(parse_build(canonical(data)),data)
  self.assertEqual(dependencies(data),['remarkable-os=3.28.0.172-r0','rm2'])
  self.assertIn('remarkable-buddies:firmware=3.28.0.172',tags(data,0))
  self.assertIn('remarkable-buddies:sdk-bundle-sha256=f9c4b44b9baf281bc47c74470ddd8d098853e79383e9323e5ff02ef2846fb477',tags(data,0))
  for section,key,wrong in [
    ('sdk','sha','1'*40),('cargo','features',[]),('build','argv',['cross','build']),
    ('binary','path','usr/bin/reader-buddy'),
  ]:
   changed=copy.deepcopy(data);changed[section][key]=wrong
   with self.subTest(section=section,key=key),self.assertRaises(Refusal):canonical(changed)

 def test_qt_editor_requires_matching_release_and_firmware(self):
  data=resident_specimen()
  data['sdk'].update(ref_kind='tagged-git',tag=RM2_QT_TAG,sha=RM2_SDK_RELEASES[RM2_QT_TAG])
  self.assertEqual(parse_build(canonical(data)),data)
  self.assertEqual(dependencies(data),['remarkable-os=3.29.2.1-r0','rm2'])
  policy=json.loads((rm2_tools()/'qt-editor-policy.json').read_bytes())
  signed=tags(data,0)
  self.assertIn('remarkable-buddies:firmware=3.29.2.1',signed)
  self.assertIn('remarkable-buddies:sdk-bundle-sha256='+policy['sdk_bundle_sha256'],signed)
  for change in (dict(sha=RM2_SDK_SHA),dict(tag='v0.2.0'),dict(ref_kind='commit-pinned',tag=None)):
   with self.subTest(change=change),self.assertRaises(Refusal):
    canonical(dict(data,sdk={**data['sdk'],**change}))

 def test_staged_policy_controls_resident_metadata_only(self):
  data=resident_specimen()
  with TemporaryDirectory() as directory:
   modules=Path(directory)
   with patch('apk_contract.__file__',str(modules/'apk_contract.py')):
    self.assertEqual(dependencies(specimen()),[])
    staged=modules/'rm2-resident'
    staged.mkdir()
    policy=staged/'policy.json'
    bundle_digest='d'*64
    policy.write_text(json.dumps(dict(firmware='9.8.7.6',sdk_bundle_sha256=bundle_digest)))
    self.assertEqual(dependencies(data),['remarkable-os=9.8.7.6-r0','rm2'])
    signed_tags=tags(data,0)
    self.assertIn('remarkable-buddies:firmware=9.8.7.6',signed_tags)
    self.assertIn('remarkable-buddies:sdk-bundle-sha256='+bundle_digest,signed_tags)
    for firmware,digest in [('9.*',bundle_digest),('9.8.7.6','')]:
     with self.subTest(firmware=firmware,digest=digest):
      policy.write_text(json.dumps(dict(firmware=firmware,sdk_bundle_sha256=digest)))
      with self.assertRaises(Refusal):dependencies(data)

 def test_checkout_uses_deployment_policy_even_with_sibling_staging_directory(self):
  with TemporaryDirectory() as directory:
   cicd=Path(directory).resolve()/'cicd'
   release=cicd/'release'
   (release/'rm2-resident').mkdir(parents=True)
   with patch('apk_contract.__file__',str(release/'apk_contract.py')):
    self.assertEqual(rm2_tools(),cicd/'deploy'/'rm2-resident')

if __name__=='__main__':unittest.main()
