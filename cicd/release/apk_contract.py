"""Offline test-key APK contract; no release or installation authority."""
import hashlib,json,re
from pathlib import Path

TARGETS={
 'armv7-unknown-linux-gnueabihf':('armv7','gnu-arm-eabihf',32,'ARM'),
 'aarch64-unknown-linux-gnu':('aarch64','gnu-aarch64',64,'AArch64'),
}
REPOSITORY='https://github.com/s116821/ReMarkableBuddies'
SDK_REPOSITORY='https://github.com/s116821/ReMarkableOpenSDK'
TAG=re.compile(r'v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\Z')
HEX40=re.compile(r'[0-9a-f]{40}\Z');HEX64=re.compile(r'[0-9a-f]{64}\Z')
PREFIX='remarkable-buddies:'
RM2_FEATURE='installed-resident-output'
RM2_PROFILE='rm2-resident-test-key'
RM2_SDK_SHA='a0c6480be6785480c2e0da76a3c06697a18efae4'
RM2_QT_TAG='v0.21.3'
RM2_SDK_RELEASES={'v0.2.0':RM2_SDK_SHA, RM2_QT_TAG:'02059aad5a001b43dfbae49ad7a750a531c45ad5'}
RM2_BINARY='home/root/.local/lib/remarkable-buddies/reader-buddy'
RM1_PROFILE='rm1-maintenance-test-key'
RM1_FIRMWARE='3.29.1.0'
RM1_BINARY=RM2_BINARY
ORDINARY_BINARY='usr/bin/reader-buddy'
DRIVE_CLIENT_ID_ENV='REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID'

class Refusal(ValueError): pass

def require(value,message):
 if not value: raise Refusal(message)

def ascii_text(value,cap):
 return isinstance(value,str) and 0<len(value)<=cap and all(32<=ord(c)<127 for c in value)

def stable(value): return ascii_text(value,64) and TAG.fullmatch(value)

def exact(value,keys):
 require(isinstance(value,dict) and set(value)==set(keys),'exact object members')

def integer(value,minimum,maximum): return type(value) is int and minimum<=value<=maximum

def digest(value,pattern=HEX64): return isinstance(value,str) and pattern.fullmatch(value)

def rm2_tools():
    release = Path(__file__).resolve().parent
    if release.name == 'release' and release.parent.name == 'cicd':
        return release.parent / 'deploy' / 'rm2-resident'
    return release / 'rm2-resident'

def approved_rm2_sdk(sdk):
    if sdk is None:
        return False
    if sdk['ref_kind'] == 'commit-pinned':
        return sdk['tag'] is None and sdk['sha'] == RM2_SDK_SHA
    return sdk['ref_kind'] == 'tagged-git' and RM2_SDK_RELEASES.get(sdk['tag']) == sdk['sha']

def rm2_policy(sdk_tag):
    require(sdk_tag is None or sdk_tag in RM2_SDK_RELEASES, 'unapproved resident SDK tag')
    name = 'qt-editor-policy.json' if sdk_tag == RM2_QT_TAG else 'policy.json'
    policy = json.loads((rm2_tools() / name).read_bytes())
    firmware = policy['firmware']
    require(isinstance(firmware, str) and re.fullmatch(r'[0-9]+(?:\.[0-9]+){3}', firmware),
            'exact RM2 firmware version')
    require(digest(policy['sdk_bundle_sha256']), 'pinned RM2 SDK bundle digest')
    return policy

def valid_drive_client_id(value):
 return isinstance(value,str) and len(value)<=256 and re.fullmatch(r'[A-Za-z0-9_-]+\.apps\.googleusercontent\.com',value) is not None

def drive_client_build_input(environment):
 """Normalize an unset workflow value and retain only the approved public input."""
 client_id=environment.get(DRIVE_CLIENT_ID_ENV,'')
 if client_id=='':
  environment.pop(DRIVE_CLIENT_ID_ENV,None)
  return {}
 require(valid_drive_client_id(client_id),'invalid public Google Desktop client ID')
 return {DRIVE_CLIENT_ID_ENV:client_id}

def validate_build(value):
 exact(value,['schema','evidence','eligibility','source','target','sdk','cargo','toolchain','build','binary'])
 require(type(value['schema']) is int and value['schema']==1 and value['evidence']=='developer-source-build' and value['eligibility']=='not-qualified','contract/evidence')
 source=value['source'];exact(source,['repository','tag','sha','epoch'])
 require(source['repository']==REPOSITORY and stable(source['tag']) and digest(source['sha'],HEX40) and integer(source['epoch'],0,2**63-1),'source identity')
 target=value['target'];exact(target,['rust_target','apk_arch','abi','elf_class','elf_machine','elf_endian','interpreter'])
 require(target['rust_target'] in TARGETS,'target')
 arch,abi,cls,machine=TARGETS[target['rust_target']]
 require((target['apk_arch'],target['abi'],target['elf_class'],target['elf_machine'],target['elf_endian'])==(arch,abi,cls,machine,'little') and ascii_text(target['interpreter'],256) and target['interpreter'].startswith('/'),'ELF/ABI')
 sdk=value['sdk']
 if sdk is not None:
  exact(sdk,['ref_kind','repository','sha','tag','manifest_sha256'])
  require(sdk['ref_kind'] in ['tagged-git','commit-pinned'] and sdk['repository']==SDK_REPOSITORY and digest(sdk['sha'],HEX40) and digest(sdk['manifest_sha256']),'SDK source')
  require(stable(sdk['tag']) if sdk['ref_kind']=='tagged-git' else sdk['tag'] is None,'SDK tag variant')
 cargo=value['cargo'];exact(cargo,['lock_sha256','metadata_identity_sha256','features'])
 require(digest(cargo['lock_sha256']) and digest(cargo['metadata_identity_sha256']) and isinstance(cargo['features'],list) and len(cargo['features'])<=64 and all(ascii_text(f,128) for f in cargo['features']) and cargo['features']==sorted(set(cargo['features'])),'Cargo identity')
 tools=value['toolchain'];exact(tools,['rustc_release','rustc_commit','rustc_host','cross_version','cross_binary_sha256','image_digest','build_configuration_sha256'])
 require(all(ascii_text(tools[k],128) for k in ['rustc_release','rustc_host','cross_version']) and (tools['rustc_commit'] is None or digest(tools['rustc_commit'],HEX40)) and all(digest(tools[k]) for k in ['cross_binary_sha256','build_configuration_sha256']) and isinstance(tools['image_digest'],str) and tools['image_digest'].startswith('sha256:') and digest(tools['image_digest'][7:]),'toolchain')
 build=value['build'];exact(build,['argv','environment','profile','source_build_helper_sha256'])
 environment=build['environment']
 require(isinstance(environment,dict),'environment')
 overrides={key:val for key,val in environment.items() if key!=DRIVE_CLIENT_ID_ENV}
 exact(overrides,['RUSTFLAGS','CFLAGS','CXXFLAGS','CPPFLAGS','LDFLAGS'])
 require(all(isinstance(v,str) and len(v)<=1024 and all(32<=ord(c)<127 for c in v) for v in overrides.values()),'environment')
 if DRIVE_CLIENT_ID_ENV in environment:
  require(valid_drive_client_id(environment[DRIVE_CLIENT_ID_ENV]),'invalid public Google Desktop client ID')
 require(isinstance(build['argv'],list) and len(build['argv'])<=64 and all(ascii_text(a,256) for a in build['argv']) and digest(build['source_build_helper_sha256']),'build command')
 resident=build['profile']==RM2_PROFILE
 maintenance=build['profile']==RM1_PROFILE
 require(resident==(RM2_FEATURE in cargo['features']),'resident Cargo feature/profile')
 if resident:
  require(arch=='armv7' and approved_rm2_sdk(sdk),'resident SDK/target')
  require(build['argv'][-2:]==['--features',RM2_FEATURE],'resident build feature argument')
 elif maintenance:
  require(arch=='armv7' and DRIVE_CLIENT_ID_ENV in environment,'RM1 ARMv7 build with public Drive client ID required')
 else:
  require(build['profile']==('legacy-no-sdk' if sdk is None else 'unqualified-development'),'build/profile')
 binary=value['binary'];exact(binary,['path','sha256','bytes','mode'])
 expected_path=RM2_BINARY if resident else RM1_BINARY if maintenance else ORDINARY_BINARY
 require(binary['path']==expected_path and digest(binary['sha256']) and integer(binary['bytes'],1,134217728) and type(binary['mode']) is int and binary['mode']==493,'binary')
 return value

def canonical(value):
 validate_build(value)
 raw=(json.dumps(value,sort_keys=True,separators=(',',':'),ensure_ascii=True)+'\n').encode('utf-8')
 require(len(raw)<=65536,'build JSON bound')
 return raw

def parse_build(raw):
 require(len(raw)<=65536,'build JSON bound')
 def pairs(items):
  result={}
  for key,value in items:
   require(key not in result,'duplicate JSON member');result[key]=value
  return result
 value=json.loads(raw.decode('utf-8'),object_pairs_hook=pairs,parse_constant=lambda _:(_ for _ in ()).throw(Refusal('nonfinite JSON')))
 require(canonical(value)==raw,'canonical build JSON bytes')
 return value

def dependencies(value):
 # Vellum's firmware package uses an APK revision, unlike the firmware tag.
 profile=value['build']['profile']
 if profile==RM2_PROFILE:return [f"remarkable-os={rm2_policy(value['sdk']['tag'])['firmware']}-r0",'rm2']
 if profile==RM1_PROFILE:return [f'remarkable-os={RM1_FIRMWARE}-r0','rm1']
 return []

def package_targets(targets):
 require(targets in (['armv7','aarch64'],['armv7']),'exact package architectures')
 return targets

def validate_package_input(build,arch,targets):
 require(build['target']['apk_arch']==arch,'input architecture')
 require((build['build']['profile']==RM1_PROFILE)==(targets==['armv7']),'exclusive RM1 maintenance package profile')

def tags(value,pkgrel):
 validate_build(value);require(integer(pkgrel,0,65535),'pkgrel')
 source,target,sdk=value['source'],value['target'],value['sdk']
 fields=dict(contract='1',evidence=value['evidence'],eligibility=value['eligibility'],**{'source-repo':source['repository'],'source-tag':source['tag'],'source-sha':source['sha'],'target':target['rust_target'],'abi':target['abi'],'pkgrel':str(pkgrel),'binary-sha256':value['binary']['sha256'],'sdk-ref':'absent' if sdk is None else sdk['ref_kind'],'profile':value['build']['profile']})
 if sdk is not None:
  fields.update({'sdk-repo':sdk['repository'],'sdk-sha':sdk['sha']})
  if sdk['ref_kind']=='tagged-git': fields['sdk-tag']=sdk['tag']
 if value['build']['profile']==RM2_PROFILE:
  policy=rm2_policy(sdk['tag'])
  fields.update({'device':'rm2','firmware':policy['firmware'],'sdk-bundle-sha256':policy['sdk_bundle_sha256']})
 if value['build']['profile']==RM1_PROFILE:
  fields.update({'device':'rm1','firmware':RM1_FIRMWARE})
 values=[PREFIX+k+'='+v for k,v in sorted(fields.items())]
 require(len(values)<=18 and sum(len(v) for v in values)<=4096 and all(len(v)<=256 and re.fullmatch(r'[a-zA-Z0-9._+,:/\[\]=\-]+',v) for v in values),'signed tag bounds/encoding')
 return values

def verify_tags(actual,value,pkgrel):
 require(isinstance(actual,list) and len(actual)<=18,'tag list')
 seen=set()
 for item in actual:
  require(isinstance(item,str) and '=' in item,'tag shape')
  name=item.split('=',1)[0];require(name not in seen,'duplicate tag');seen.add(name)
 require(actual==tags(value,pkgrel),'exact signed tag set/order/value')
