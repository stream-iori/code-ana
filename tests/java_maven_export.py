#!/usr/bin/env python3
"""Explicit Maven preparation fixture; product indexing never invokes Maven."""
import hashlib, json, os, pathlib, shlex, subprocess, tempfile, time
ROOT=pathlib.Path(__file__).resolve().parents[1]
from product_support import BIN
WORKER=os.environ.get('CODEANA_TEST_MAVEN_WORKER', str(ROOT/'lang-java-adaptor/target/maven-input-worker.jar'))
with tempfile.TemporaryDirectory(prefix='codeana-maven-fixture-') as tmp:
    root=pathlib.Path(tmp)
    pom=root/'pom.xml'
    pom.write_text('''<project xmlns="http://maven.apache.org/POM/4.0.0"><modelVersion>4.0.0</modelVersion><groupId>dev.codeana.fixture</groupId><artifactId>export-fixture</artifactId><version>1</version><properties><maven.compiler.source>1.8</maven.compiler.source><maven.compiler.target>1.8</maven.compiler.target></properties><profiles><profile><id>fixture</id><properties><fixture.marker>true</fixture.marker></properties></profile></profiles></project>''')
    output=root/'.code-ana/java-inputs.json'
    receipt=root/'receipt.txt'
    args=[str(BIN/'codeana-export-java-inputs'),'--extension',WORKER,'--project',str(root),'--offline']
    subprocess.run([*args,'--output',str(output),'--export',str(receipt)],check=True,timeout=180)
    assert f'manifest: {output}' in receipt.read_text()
    duplicate=root/'same-path.json'
    result=subprocess.run([*args,'--output',str(duplicate),'--export',str(duplicate)],
                          capture_output=True,timeout=15)
    assert result.returncode and b'distinct destinations' in result.stderr and not duplicate.exists()
    original=output.read_bytes()
    result=subprocess.run([*args,'--output',str(output)],capture_output=True,timeout=15)
    assert result.returncode and b'output must not exist' in result.stderr and output.read_bytes()==original
    failed=root/'failed.json'
    result=subprocess.run([*args,'--output',str(failed),'--maven',str(root/'missing-mvn')],
                          capture_output=True,timeout=15)
    assert result.returncode and b'Maven executable required' in result.stderr and not failed.exists()
    started=root/'maven-started'
    slow=root/'slow-mvn'
    slow.write_text(f'#!/bin/sh\nprintf ready > {shlex.quote(str(started))}\nexec /bin/sleep 30\n')
    slow.chmod(0o755)
    slow_args=[*args,'--output',str(failed),'--maven',str(slow)]
    result=subprocess.run([*slow_args,'--timeout','1'],capture_output=True,timeout=10)
    assert result.returncode and b'MAVEN_INPUTS_TIMEOUT' in result.stderr and not failed.exists()
    started.unlink()
    with subprocess.Popen([*slow_args,'--timeout','20'],stdout=subprocess.PIPE,stderr=subprocess.PIPE) as process:
        try:
            deadline=time.monotonic()+5
            while not started.exists() and process.poll() is None and time.monotonic()<deadline:
                time.sleep(.02)
            assert started.exists(), 'Maven process did not start'
            process.terminate()
            stdout, stderr=process.communicate(timeout=5)
            assert process.returncode==130, (stdout,stderr)
            assert not failed.exists()
        finally:
            if process.poll() is None:
                process.kill()
    value=json.loads(output.read_text())
    assert value['schema_version']==5
    assert value['controls']['pom.xml']==hashlib.sha256(pom.read_bytes()).hexdigest()
    assert len(value['effective_model_sha256'])==64
    assert len(value['active_profiles_sha256'])==64
    assert value['selected_profiles']==[]
    assert value['external_controls']
    module=value['modules'][0]
    assert module['root']=='.' and module['source_version']=='8'
    assert module['source_roots']==[dict(path='src/main/java',scope='MAIN',generated=False,generated_from={}),dict(path='src/test/java',scope='TEST',generated=False,generated_from={})]
    assert module['classpath']==dict(MAIN=[],TEST=[])
    explicit=root/'.code-ana/explicit-inputs.json'
    subprocess.run([str(BIN/'codeana-export-java-inputs'),'--extension',WORKER,'--project',str(root),'--output',str(explicit),'--profile','fixture'],check=True,timeout=180)
    selected=json.loads(explicit.read_text())
    assert selected['selected_profiles']==['fixture']
    assert selected['active_profiles_sha256']!=value['active_profiles_sha256']
    assert not list(root.rglob('*.class'))
    original_pom = pom.read_text()
    for encoding in ('UTF-8', 'GBK', 'UTF-16'):
        xml = f'<?xml version="1.0" encoding="{encoding}"?>' + original_pom.replace('</project>', '<name>中文</name></project>')
        pom.write_bytes(xml.encode(encoding))
        encoded = root/'.code-ana'/f'{encoding}.json'
        subprocess.run([*args, '--output', str(encoded)], check=True, timeout=180)
        assert json.loads(encoded.read_text())['controls']['pom.xml'] == hashlib.sha256(pom.read_bytes()).hexdigest()
    print('explicit real Maven effective model and ordered classpath export: passed')
