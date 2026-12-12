"""Prepared Java, Rust, Python and JS/TS projects."""
import json
import subprocess
from prepared_product_support import PreparedHarness


class PreparedMixedHarness(PreparedHarness):
    copy_fixture = False
    required_backends = frozenset({'java','rust','python','typescript'})

    def prepare_fixture(self):
        for name in ('java','rust','python','script'):
            (self.project/name).mkdir()
        (self.project/'java/src/main/java').mkdir(parents=True)
        (self.project/'java/src/main/java/Stock.java').write_text('public class Stock { public static int stock() { return 1; } }\n')
        (self.project/'java/pom.xml').write_text('<project><modelVersion>4.0.0</modelVersion><groupId>fixture</groupId><artifactId>stock</artifactId><version>1</version><properties><maven.compiler.source>8</maven.compiler.source><maven.compiler.target>8</maven.compiler.target></properties></project>')
        (self.project/'rust/src').mkdir()
        (self.project/'rust/Cargo.toml').write_text('[workspace]\n[package]\nname="stock"\nversion="0.1.0"\nedition="2024"\n')
        (self.project/'rust/src/lib.rs').write_text('pub fn stock() -> i32 { 1 }\n')
        subprocess.run(['cargo','generate-lockfile','--offline'],cwd=self.project/'rust',check=True,capture_output=True)
        (self.project/'python/pyproject.toml').write_text('[project]\nname="stock"\nversion="1"\nrequires-python=">=3.12"\n[tool.setuptools.packages.find]\nwhere=["."]\n')
        (self.project/'python/stock.py').write_text('def stock():\n    return 1\n')
        (self.project/'script/a.ts').write_text('export function stock(value: number) { return value + 1; }\n')
        js = self.project/'script/b.js'
        js.write_text('import {stock} from "./a"; stock(1);\n')
        (self.project/'script/tsconfig.json').write_text(json.dumps({'compilerOptions':{'noLib':True,'allowJs':True,'module':'ESNext','moduleResolution':'bundler'},'include':['*.ts','*.js']}))
        self.config = ('schema_version=1\nkind="project"\n[resources.index]\n'
            '[languages.java]\nenabled=true\n[languages.java.analysis]\nsource_version="8"\ntoolchain="java8"\nclasspath="existing"\nvm_classpath=true\n'
            + ''.join('[languages.'+name+']\nenabled=true\n' for name in ('rust','python','javascript','typescript'))+'[inputs]\n')
        for name,language in [('java','java'),('rust','rust'),('python','python'),('script','typescript')]:
            self.config += f'[[inputs.entries]]\nid="{name}"\nlanguage="{language}"\nroot="{name}"\n'
            if name == 'java': self.config += '[inputs.entries.java]\noffline=true\n'
        self.write_config()
        return js
