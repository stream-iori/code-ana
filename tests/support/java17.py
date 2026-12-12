"""Project with Java 17 sources and matching toolchain."""
import shutil
from product_support import JavaProductHarness, FIX


class Java17Harness(JavaProductHarness):
    def setUp(self):
        super().setUp()
        self.jdk = self.select_java_toolchain(17)
        config = self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('source_version = "8"', 'source_version = "17"').replace('toolchain = "java8"', 'toolchain = "java17"'))
        shutil.rmtree(self.project/'src')
        self.source = self.project/'src/fixture/modern/Modern.java'
        self.source.parent.mkdir(parents=True)
        fixture = FIX/'java17/Modern.java'
        if not fixture.exists():
            fixture = FIX/'java-native/java17/Modern.java'
        shutil.copy2(fixture, self.source)
