import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync, readdirSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { Parser, Lexer, Evaluator, data } from '@actions/expressions';
const root = fileURLToPath(new URL('../../..', import.meta.url));
const workflow = name => parse(readFileSync(path.join(root, '.github/workflows', name + '.yml'), 'utf8'));
const expr = text => String.fromCharCode(36) + '{{ ' + text + ' }}';
const manager = false;

test('strict package build inputs require deliberate manual execution and normal Git custody', () => {
  const w = workflow('package-build-inputs');
  assert.deepEqual(Object.keys(w.on), ['workflow_dispatch']);
  assert.equal(w.on.workflow_dispatch.inputs.execute_build.default, false);
  assert.equal(w.jobs.inputs.if, expr('inputs.execute_build == true'));
  assert.deepEqual(w.permissions, {contents: 'read'});
  assert.equal(w.jobs.inputs['runs-on'], 'ubuntu-latest');
  assert.equal(w.jobs.inputs['timeout-minutes'], 55);
  const steps = w.jobs.inputs.steps;
  const checkouts = steps.filter(s => s.uses?.startsWith('actions/checkout@'));
  assert.equal(checkouts.length, 3);
  for (const step of checkouts) {
    assert.equal(step.with['set-safe-directory'], false);
    assert.equal(step.with['persist-credentials'], false);
    assert.equal(step.with['fetch-depth'], 0);
  }
  const build = steps.find(s => /apk_build_inputs.py/.test(s.run ?? ''));
  assert(build);
  assert.equal(w.on.workflow_dispatch.inputs.google_desktop_client_id.required, false);
  assert.equal(build.env.REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID, expr('inputs.google_desktop_client_id'));
  assert.match(build.run, /--source-sha "\$RELEASE_SHA"/);
  assert.match(build.run, /--producer-sha "\$PRODUCER_SHA"/);
  for (const step of steps) {
    assert(!/apk_builder.py|apk_generate.py|safe\.directory|chown|chmod|workflow run/.test(step.run ?? ''));
    assert(!/\$\{\{\s*inputs\./.test(step.run ?? ''));
  }
  const uploads = steps.filter(s => s.uses?.startsWith('actions/upload-artifact@'));
  assert.equal(uploads.length, 2);
  assert.equal(uploads[1].if, expr('failure()'));
  for (const step of uploads) assert.equal(step.with['retention-days'], 14);
  assert(!uploads.some(s => /package-build-cache\s*$/.test(s.with.path)));
});

test('configuration schema replay reuses the locked engine and proven normal host binary', () => {
  const checks = workflow('ci').jobs.checks.steps;
  const step = checks.find(s => s.name === 'Validate embedded configuration schema using the existing host command');
  assert(step);
  assert.equal(step.env.CARGO_MESSAGES, expr('runner.temp') + '/current-cargo-test.jsonl');
  assert.match(step.run, /from capture_producer import select_command/);
  assert.match(step.run, /check_configuration_schema\.mjs --validator.*fixtures\/node_modules\/ajv\/dist\/2020\.js.*--binary "\$binary"/);
  assert(!/cargo (build|test)|npm (install|ci)/.test(step.run));
  assert(checks.indexOf(step) > checks.findIndex(s => /npm audit --prefix cicd\/release\/fixtures/.test(s.run ?? '')));
  assert(checks.indexOf(step) > checks.findIndex(s => /cargo test --locked --all-features --message-format=json/.test(s.run ?? '')));
  const pkg = JSON.parse(readFileSync(path.join(root, 'cicd/release/fixtures/package.json'), 'utf8'));
  const lock = JSON.parse(readFileSync(path.join(root, 'cicd/release/fixtures/package-lock.json'), 'utf8'));
  assert.equal(pkg.devDependencies.ajv, '8.20.0');
  assert.equal(lock.packages['node_modules/ajv'].version, pkg.devDependencies.ajv);
});

test('native bootstrap diagnostics stay outside official release inventory', () => {
  const pipeline = workflow('pipeline');
  const build = pipeline.jobs.build;
  const compile = build.steps.find(s => /--example resident_bootstrap_observer/.test(s.run ?? ''));
  const archive = build.steps.find(s => s.with?.name?.startsWith('resident-observer-'));
  assert.equal(compile.if, expr('!inputs.release'));
  assert.equal(archive.if, expr('!inputs.release'));
  assert.equal(compile.env.READER_BUDDY_CANDIDATE_SHA, expr('steps.freeze.outputs.sha'));
  assert.match(compile.run, /--locked --release --target armv7-unknown-linux-gnueabihf/);
  assert.match(compile.run, /--example resident_bootstrap_control --features development-resident-bootstrap/);
  assert.match(compile.run, /--example resident_bootstrap_observer --features development-resident-bootstrap/);
  assert.match(compile.run, /sha256sum resident_bootstrap_observer resident_bootstrap_control/);
  const applicationBuild = build.steps.find(s => /cicd\/release\/build.py build/.test(s.run ?? ''));
  assert.equal(applicationBuild.env.REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID,
    expr('vars.REMARKABLE_BUDDIES_GOOGLE_DESKTOP_CLIENT_ID'));
  assert.ok(!JSON.stringify(applicationBuild).includes('development-resident-bootstrap'));
  assert.ok(!pipeline.jobs.release.steps.some(s => JSON.stringify(s).includes('resident-observer')));
  assert.ok(build.steps.indexOf(compile) > build.steps.findIndex(s => /cicd\/release\/build.py build/.test(s.run ?? '')));
});

test('PR and main job budgets include every matrix expansion', () => {
  const ci = workflow('ci'), pipeline = workflow('pipeline');
  const count = job => {
    if (!job.strategy) return 1;
    assert.deepEqual(Object.keys(job.strategy.matrix), ['os'], 'Account for every added matrix dimension');
    return job.strategy.matrix.os.length;
  };
  const common = count(ci.jobs.checks) + count(pipeline.jobs.build) + count(pipeline.jobs.integration);
  assert.equal(common + count(ci.jobs.title), manager ? 5 : 4);
  assert.equal(common + count(pipeline.jobs.release), manager ? 5 : 4);
  for (const file of readdirSync(path.join(root, '.github/workflows')).filter(f => /\.ya?ml$/.test(f))) {
    if (['ci.yml','pipeline.yml','pr-title.yml'].includes(file)) continue;
    const triggers = parse(readFileSync(path.join(root, '.github/workflows', file), 'utf8')).on;
    const names = typeof triggers === 'string' ? [triggers] : Array.isArray(triggers) ? triggers : Object.keys(triggers ?? {});
    assert.ok(!names.some(event => ['push','pull_request','pull_request_target'].includes(event)),
      file + ' adds a separate PR/push workflow; incorporate its jobs into the stage budget');
  }
});

test('four stages preserve platform coverage and block dependent jobs on failure', () => {
  const ci = workflow('ci'), pipeline = workflow('pipeline');
  assert.deepEqual(Object.keys(ci.jobs), ['title','checks','application']);
  assert.deepEqual(Object.keys(pipeline.jobs), ['build','integration','release']);
  assert.deepEqual(ci.on.push.branches, ['main']);
  assert.equal(ci.on.pull_request_target, undefined);
  assert.equal(ci.jobs.title.if, "github.event_name == 'pull_request'");
  assert.equal(ci.jobs.checks.needs, 'title');
  assert.equal(ci.jobs.checks.if, "!cancelled() && (github.event_name == 'push' || needs.title.result == 'success') && needs.title.outputs.body_only != 'true'");
  assert.deepEqual(ci.jobs.application.needs, ['title','checks']);
  assert.equal(ci.jobs.application.if, "!cancelled() && needs.checks.result == 'success' && needs.checks.outputs.application == 'true'");
  assert.equal(pipeline.jobs.build.needs, undefined);
  assert.deepEqual(pipeline.jobs.integration.needs, 'build');
  assert.deepEqual(pipeline.jobs.release.needs, ['build','integration']);
  assert.equal(pipeline.jobs.release.if, 'inputs.release');
  assert.equal(pipeline.concurrency.queue, 'max');
  assert.equal(pipeline.concurrency['cancel-in-progress'], false);
  assert.equal(ci.jobs.checks['continue-on-error'], undefined);
  for (const job of [ci.jobs.title, ...Object.values(pipeline.jobs)]) {
    assert.equal(job['continue-on-error'], undefined);
    assert.ok(!/always\(|cancelled\(|failure\(/.test(job.if ?? ''));
  }
  assert.equal(ci.jobs.checks.strategy, undefined);
  assert.equal(ci.jobs.checks['runs-on'], 'ubuntu-latest');
  if (manager) {
    assert.deepEqual(pipeline.jobs.integration.strategy.matrix.os, ['ubuntu-latest','windows-latest']);
    assert.equal(pipeline.jobs.build['runs-on'], 'ubuntu-latest');
  } else {
    assert.equal(pipeline.jobs.integration.strategy, undefined);
  }
  assert.equal(ci.jobs.checks.defaults.run.shell, 'bash');
  assert.equal(pipeline.jobs.integration.defaults.run.shell, 'bash');
});

test('predecessor qualification reuses the normal command inside Checks without another PR workflow', () => {
  const ci = workflow('ci');
  const steps = ci.jobs.checks.steps;
  const qualify = steps.findIndex(s => s.uses === './.github/actions/predecessor-library');
  const guard = steps.findIndex(s => /node --test cicd\/release\/fixtures\/workflow/.test(s.run ?? ''));
  const hostTests = steps.find(s => /cargo test --locked --all-features/.test(s.run ?? ''));
  assert.ok(qualify > guard && guard >= 0);
  assert.match(hostTests.run, /--message-format=json/);
  assert.match(hostTests.run, /exit "\$status"/);
  assert.equal(steps[qualify].with.source_sha, expr('github.sha'));
  assert.equal(steps[qualify].with.source_head, expr('github.event.pull_request.head.sha || github.sha'));
  assert.equal(steps[qualify].if, hostTests.if);
  const action = parse(readFileSync(path.join(root, '.github/actions/predecessor-library/action.yml'), 'utf8'));
  assert.equal(action.runs.using, 'composite');
  const build = action.runs.steps.find(s => /cargo build/.test(s.run ?? ''));
  assert.match(build.run, /--example rem23_old_storage_lease/);
  assert.match(build.run, /--target-dir "\$GITHUB_WORKSPACE\/target"/);
  assert.ok(!/--bin reader-buddy/.test(JSON.stringify(action)), 'reuse existing current command, do not rebuild it');
  assert.equal(action.runs.steps.at(-1).if, 'always()');
});

function evaluate(text, context, canceled = false) {
  const source = String(text).replace(/^\$\{\{\s*|\s*\}\}$/g, '');
  const functions = new Map([['cancelled', {
    name: 'cancelled', minArgs: 0, maxArgs: 0,
    call: () => new data.BooleanData(canceled)
  }]]);
  const ast = new Parser(new Lexer(source).lex().tokens, Object.keys(context), [...functions.values()]).parse();
  return new Evaluator(ast, JSON.parse(JSON.stringify(context), data.reviver), functions).evaluate();
}
function bodyOnly(event) {
  const step = workflow('ci').jobs.title.steps.find(s => s.id === 'metadata');
  const match = step.run.match(/jq -r '([\s\S]*?)' "\$GITHUB_EVENT_PATH"/);
  assert.ok(match, 'Exercise the actual workflow jq predicate');
  const result = spawnSync(process.env.METADATA_JQ || 'jq', ['-r', match[1]], {
    input: JSON.stringify(event), encoding: 'utf8', windowsHide: true
  });
  assert.ifError(result.error); assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout.trim(), /^(true|false)$/);
  return result.stdout.trim();
}
test('structured body-only predicate refuses base, mixed, missing and unknown details', () => {
  for (const from of ['', 'old body', '{"title":"not an event key","base":{}}'])
    assert.equal(bodyOnly({action:'edited',changes:{body:{from}}}), 'true');
  const base = {ref:{from:'old-base'},sha:{from:'a'.repeat(40)}};
  for (const changes of [undefined, null, {}, [], 'body', {title:{from:'old'}}, {base},
    {body:{from:'old'},title:{from:'old'}}, {body:{from:'old'},base},
    {body:{from:'old'},unknown:true}, {unknown:true}, {body:{}},
    {body:{from:null}}, {body:{from:7}}, {body:{from:true}},
    {body:{from:'old',unknown:true}}, {body:'old'}])
    assert.equal(bodyOnly({action:'edited',changes}), 'false', JSON.stringify(changes));
  assert.equal(bodyOnly({action:'synchronize',changes:{body:{from:'old'}}}), 'false');
});
test('actual names and guards isolate metadata without masking normal application results', () => {
  const ci = workflow('ci');
  const metadataIndex = ci.jobs.title.steps.findIndex(s => s.id === 'metadata');
  assert.ok(metadataIndex >= 0 && metadataIndex < ci.jobs.title.steps.findIndex(s => s.uses?.startsWith('amannn/')));
  assert.equal(ci.jobs.title.outputs.body_only, expr('steps.metadata.outputs.body_only'));
  for (const body_only of ['true','false','']) {
    const context = {github:{event_name:'pull_request'}, needs:{
      title:{result:'success',outputs:{body_only,application:'true'}},
      checks:{result:body_only==='true'?'skipped':'success',outputs:{application:'true'}}
    }};
    assert.equal(evaluate(ci.jobs.checks.name,context).coerceString(), body_only==='true'?'PR metadata (no source checks)':'Checks');
    assert.equal(evaluate(ci.jobs.application.name,context).coerceString(), body_only==='true'?'PR metadata (no artifact jobs)':'application');
    assert.equal(evaluate(ci.jobs.checks.if,context).coerceString(), body_only==='true'?'false':'true');
    assert.equal(evaluate(ci.jobs.application.if,context).coerceString(), body_only==='true'?'false':'true');
    context.needs.title.result='failure';
    assert.equal(evaluate(ci.jobs.checks.if,context).coerceString(),'false');
    if (body_only==='true') assert.notEqual(evaluate(ci.jobs.checks.name,context).coerceString(),'Checks');
  }
});
test('main skipped-title and failed or canceled prerequisites keep real stage gates', () => {
  const ci = workflow('ci');
  const context = {github:{event_name:'push'},needs:{
    title:{result:'skipped',outputs:{}},checks:{result:'success',outputs:{application:'true'}}
  }};
  assert.equal(evaluate(ci.jobs.checks.if,context).coerceString(),'true');
  assert.equal(evaluate(ci.jobs.application.if,context).coerceString(),'true');
  assert.equal(evaluate(ci.jobs.checks.name,context).coerceString(),'Checks');
  assert.equal(evaluate(ci.jobs.application.name,context).coerceString(),'application');
  for (const result of ['failure','cancelled','skipped']) {
    context.needs.checks.result=result;
    assert.equal(evaluate(ci.jobs.application.if,context).coerceString(),'false');
  }
  assert.equal(evaluate(ci.jobs.checks.if,context,true).coerceString(),'false');
  assert.equal(evaluate(ci.jobs.application.if,context,true).coerceString(),'false');
});

test('common source and dependency checks have exactly one owning job', () => {
  const checks = workflow('ci').jobs.checks;
  const pipeline = workflow('pipeline');
  const common = /cargo (?:fmt|clippy|test)|npm (?:run lint|test|run test:release|audit)|unittest discover|node --test cicd\/release\/fixtures\/workflow/;
  const sourceChecks = checks.steps.filter(step => common.test(step.run ?? ''));
  assert.ok(sourceChecks.length >= 4);
  assert.equal(checks.steps.filter(step => step.run === 'npm audit --prefix cicd/release/fixtures').length, 1);
  const tools = checks.steps.find(step => step.uses === './.github/actions/release-tools');
  assert.notEqual(tools.with?.['audit-dependencies'], 'false');
  for (const [jobName, job] of Object.entries(pipeline.jobs)) {
    for (const step of job.steps) {
      assert.ok(!common.test(step.run ?? ''), jobName + ' repeats a Checks-owned suite: ' + step.run);
      if (step.uses === './.github/actions/release-tools')
        assert.equal(step.with?.['audit-dependencies'], 'false', jobName + ' repeats the locked Python dependency audit');
    }
  }
  const action = parse(readFileSync(path.join(root, '.github/actions/release-tools/action.yml'), 'utf8'));
  assert.equal(action.inputs['audit-dependencies'].default, 'true');
  const audit = action.runs.steps.find(step => /pip_audit/.test(step.run ?? ''));
  assert.equal(audit.if, "inputs.audit-dependencies == 'true'");
});

test('docs-only runs retain title checks without compiling or entering the release queue', () => {
  const ci = workflow('ci'), pipeline = workflow('pipeline'), title = workflow('pr-title');
  assert.deepEqual(title.on.pull_request['branches-ignore'], ['main']);
  const steps = ci.jobs.checks.steps;
  assert.equal(steps.find(s => s.id === 'paths').with['predicate-quantifier'], 'every');
  assert.equal(ci.jobs.checks.outputs.application, expr("github.event_name == 'pull_request' && needs.title.outputs.application || steps.paths.outputs.application"));
  assert.equal(steps.find(s => s.id === 'paths').if, "github.event_name == 'push'");
  assert.equal(ci.jobs.title.outputs.application, expr('steps.paths.outputs.application'));
  assert.equal(ci.jobs.title.steps.find(s => s.id === 'paths').if, undefined, 'PR admission must actually classify its changed files');
  const titleSteps = ci.jobs.title.steps.filter(s => s.uses?.startsWith('amannn/'));
  assert.equal(titleSteps.length, 2);
  assert.ok(titleSteps.some(s => s.if.includes("outputs.application == 'true'")));
  assert.ok(titleSteps.some(s => s.if.includes("outputs.application != 'true'")));
  for (const step of steps) {
    if (/cargo |npm |node --test|pip install/.test(step.run ?? '') ||
        /rust-toolchain|setup-node|\.github\/actions\/release-tools/.test(step.uses ?? ''))
      assert.ok(step.if?.startsWith("(needs.title.outputs.application == 'true' || steps.paths.outputs.application == 'true')"), step.name ?? step.run ?? step.uses);
  }
  assert.equal(ci.concurrency, undefined, 'Docs runs must not enter the application queue');
  assert.ok(pipeline.concurrency);
  assert.equal(ci.jobs.application.with.release, expr("github.event_name == 'push' && github.ref == 'refs/heads/main'"));
});

test('only release may publish and it consumes the exact build artifacts without rebuilding', () => {
  const ci = workflow('ci'), pipeline = workflow('pipeline');
  assert.notEqual(ci.jobs.checks.permissions?.contents, 'write');
  for (const [name, job] of Object.entries(pipeline.jobs))
    if (name !== 'release') assert.notEqual(job.permissions?.contents, 'write');
  const build = pipeline.jobs.build, integration = pipeline.jobs.integration, release = pipeline.jobs.release;
  const freeze = build.steps.findIndex(s => s.id === 'freeze');
  const compile = build.steps.findIndex(s => /cicd\/release\/build.py build/.test(s.run ?? ''));
  assert.ok(freeze >= 0 && compile > freeze);
  assert.match(build.steps[freeze].run, /version --print-tag/);
  assert.ok(!build.steps.some(s => /--push|PATCH |POST /.test(s.run ?? '')));
  assert.ok(!integration.steps.some(s => /cicd\/release\/build.py build|cargo build|npm run build/.test(s.run ?? '')));
  for (const job of [integration, release]) {
    const downloads = job.steps.filter(s => s.uses?.startsWith('actions/download-artifact'));
    assert.ok(downloads.some(s => s.with['artifact-ids'] === expr('needs.build.outputs.artifact_id')));
  }
  assert.equal(release.env.TAG, expr('needs.build.outputs.tag'));
  assert.equal(release.env.SHA, expr('needs.build.outputs.sha'));
  const tag = release.steps.findIndex(s => s.name === 'Official tag only after every preceding job passed');
  assert.ok(tag > release.steps.findIndex(s => s.name === 'Verify the exact integration-tested upload inventory'));
  assert.ok(!release.steps.some(s => /cross build|npm run build|coordinator\.py/.test(s.run ?? '')));
  const upload = release.steps.find(s => s.uses === 'svenstaro/upload-release-action@29e53e917877a24fad85510ded594ab3c9ca12de');
  assert.equal(upload.with.overwrite, false); assert.equal(upload.with.draft, true);
  assert.equal(upload.with.promote, false); assert.equal(upload.with.check_duplicates, true);
  assert.equal(upload.with.release_id, expr('steps.retained.outputs.release_id'));
});

if (manager) test('Windows integration stops at each failed native command', () => {
  const integration = workflow('pipeline').jobs.integration;
  const step = integration.steps.find(s => s.if === "runner.os == 'Windows'" && /npm run test:hosts/.test(s.run ?? ''));
  assert.ok(step);
  const commands = step.run.trim().split('\n').map(s => s.trim());
  assert.deepEqual(commands.slice(0, 4), ['npm run test:hosts','npm run test:package','npm run test:wired-hosts','npm run test:wired-hosts -- --packaged']);
  assert.ok(commands.every(command => /^npm run test:[a-z-]+(?: -- --packaged)?$/.test(command)));
  assert.equal(step.shell ?? integration.defaults.run.shell, 'bash');
  for (let failAt=1; failAt<=commands.length; failAt++) {
    const setup = 'calls=0\nnpm() { calls=$((calls+1)); printf "called:%s\\n" "$calls"; if test "$calls" -eq ' + failAt + '; then return 17; fi; }\n';
    const result = spawnSync(process.env.CI_BASH || 'bash', ['--noprofile','--norc','-e','-o','pipefail','-c',setup+step.run],
      {encoding:'utf8', windowsHide:true});
    assert.ifError(result.error);
    assert.equal(result.status, 17, result.stderr);
    assert.equal(result.stdout.trim().split('\n').length, failAt, 'Commands after a failure must not run');
  }
});
