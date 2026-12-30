project(
    'readcon-core',
    'c',
    # One line of text. https://mesonbuild.com/Reference-manual_functions.html#project
    version: files('VERSION'),
    meson_version: '>=1.3.0',
    default_options: [
        'buildtype=debugoptimized',
        'warning_level=3',
        'c_std=c99',
        'b_ndebug=if-release',
    ],
    license: 'MIT',
)

# Shipped C/C++ headers. cbindgen is maintainer-only
# (scripts/regen-capi-headers.sh); wrap and FetchContent consumers never run it.
fs = import('fs')
_msproot = meson.project_source_root()
_mbproot = meson.project_build_root()
_incdir = include_directories('include')

if not fs.is_file(_msproot / 'include' / 'readcon-core.h')
    error(
        'missing shipped header include/readcon-core.h; maintainers run scripts/regen-capi-headers.sh',
    )
endif

cc = meson.get_compiler('c')
cargo_prog = find_program('cargo', required: true)
rustc_prog = find_program('rustc', required: true)
_py = find_program('python3', 'python')
_rv = run_command(rustc_prog, '--version', check: false)
if _rv.returncode() != 0
    # wrapdb qemu Alpine loongarch64/riscv64: rustc --version SIGABRT (scudo).
    # wrapdb treats this exact phrase as an architecture skip.
    error('unsupported architecture')
endif
_rv_bits = _rv.stdout().strip().split()
if _rv_bits.length() < 2 or not _rv_bits[1].version_compare('>= 1.91.1')
    error('readcon-core requires rustc >= 1.91.1')
endif

# Ninja rejects a newline in a rule, so the compiler argv is a build-dir
# file. The cargo script strips a ccache prefix and, only when the
# remaining command is not plain cc, passes that full command as CC and
# as the linker for the cargo target (CARGO_BUILD_TARGET, else the host).
_cc_list = _mbproot / 'readcon-meson-cc.txt'
_write_cc = [
    _py,
    '-c',
    'import pathlib, sys; pathlib.Path(sys.argv[1]).write_text(chr(10).join(sys.argv[2:]) + chr(10))',
    _cc_list,
]
foreach _cc_part : cc.cmd_array()
    _write_cc += [_cc_part]
endforeach
run_command(_write_cc, check: true)
_cargo_env = {'READCON_MESON_CC_FILE': _cc_list}
_meson_c_args = get_option('c_args')
if _meson_c_args.length() > 0
    _cargo_env += {'CFLAGS': ' '.join(_meson_c_args)}
endif
_meson_link_args = get_option('c_link_args')
if _meson_link_args.length() > 0
    # Ninja rejects a newline in a rule, same as the compiler argv.
    _link_list = _mbproot / 'readcon-meson-link-args.txt'
    _write_link = [
        _py,
        '-c',
        'import pathlib, sys; pathlib.Path(sys.argv[1]).write_text(chr(10).join(sys.argv[2:]) + chr(10))',
        _link_list,
    ]
    foreach _link_part : _meson_link_args
        _write_link += [_link_part]
    endforeach
    run_command(_write_link, check: true)
    _cargo_env += {'READCON_MESON_LINK_ARGS_FILE': _link_list}
endif

_rust_sys_deps = []
_needs_cxx = false
foreach _part : get_option('cargo_features').split(',')
    _name = _part.strip()
    if _name == 'zstd' or _name == 'chemfiles' or _name.startswith('chemfiles')
        _needs_cxx = true
    endif
endforeach
_cxx_libdir = ''
if _needs_cxx and host_machine.system() == 'linux'
    _stdcxx_probe = run_command('g++', '-print-file-name=libstdc++.so', check: false)
    if _stdcxx_probe.returncode() == 0
        _stdcxx_file = _stdcxx_probe.stdout().strip()
        if _stdcxx_file != '' and _stdcxx_file != 'libstdc++.so'
            _cxx_libdir = fs.parent(_stdcxx_file)
        endif
    endif
endif
if host_machine.system() == 'linux'
    _rust_sys_deps += [
        dependency('threads'),
        cc.find_library('dl', required: true),
        cc.find_library('m', required: true),
    ]
    if _needs_cxx
        _stdcxx_dirs = _cxx_libdir != '' ? [_cxx_libdir] : []
        _rust_sys_deps += cc.find_library('stdc++', dirs: _stdcxx_dirs, required: true)
    endif
elif host_machine.system() == 'darwin'
    _rust_sys_deps += [dependency('threads')]
    if _needs_cxx
        _rust_sys_deps += cc.find_library('c++', required: true)
    endif
elif host_machine.system() == 'android'
    if _needs_cxx
        _rust_sys_deps += cc.find_library('c++', required: true)
    endif
elif host_machine.system() == 'windows'
    _rust_sys_deps += [
        cc.find_library('ws2_32', required: true),
        cc.find_library('userenv', required: true),
        cc.find_library('bcrypt', required: true),
        cc.find_library('ntdll', required: true),
    ]
endif

if host_machine.system() == 'windows'
    _cargo_shared = 'readcon_core.dll'
    if cc.get_argument_syntax() == 'msvc'
        _cargo_static = 'readcon_core.lib'
    else
        _cargo_static = 'libreadcon_core.a'
    endif
else
    _so = host_machine.system() == 'darwin' ? '.dylib' : '.so'
    _cargo_shared = 'libreadcon_core' + _so
    _cargo_static = 'libreadcon_core.a'
endif

_profile = get_option('buildtype') == 'debug' ? 'debug' : 'release'

_src_rs = run_command(
    _py,
    '-c',
    'from pathlib import Path; print("\\n".join(str(p) for p in sorted(Path("src").rglob("*.rs"))))',
    check: true,
).stdout().strip().split('\n')

readcon_cargo = custom_target(
    'readcon-cargo',
    input: files('Cargo.toml', 'src/lib.rs'),
    depend_files: files('Cargo.lock', 'build.rs', 'support/chemfiles_link.rs') + files(_src_rs),
    output: [_cargo_shared, _cargo_static],
    command: [
        _py,
        files('scripts/meson_cargo_build.py'),
        '--cargo', cargo_prog.full_path(),
        '--src-root', _msproot,
        '--target-dir', _mbproot / 'cargo-target',
        '--profile', _profile,
        '--features', get_option('cargo_features'),
        '--separate-crate-types',
        '--cdylib-features', 'capi,mimalloc-allocator',
        '--staticlib-features', 'capi,static_system_alloc',
        '--staticlib-no-lto',
        '--cxx-link-features', 'zstd,chemfiles',
        '--meson-cc-file-env', 'READCON_MESON_CC_FILE',
        '--meson-link-args-file-env', 'READCON_MESON_LINK_ARGS_FILE',
        '--shared-name', _cargo_shared,
        '--static-name', _cargo_static,
        '--out-shared', '@OUTPUT0@',
        '--out-static', '@OUTPUT1@',
    ],
    env: _cargo_env,
    build_by_default: true,
    install: true,
    install_dir: [get_option('libdir'), get_option('libdir')],
    # Meson guesses the tag of a .so, not that of a .dylib. An install of the
    # runtime files leaves out a library without a tag.
    install_tag: ['runtime', 'devel'],
)

install_headers(
    'include/readcon-core.h',
    'include/readcon-core.hpp',
    'include/readcon-metatensor.h',
    'include/readcon-core-version.h',
)

# link_args carries the cargo archive; Meson must not
# promote an installed static consumer to link_whole (custom_target is not
# a library target). The cargo outputs themselves cannot be consumer
# sources: a static consumer would hand the archive to ar as an input.
# A generated header that depends on the cargo target gives every
# consumer the build ordering instead; a header needs no compiler in the
# consumer, so C and C++ projects both take it.
_readcon_link_args = []
_readcon_link_with = []
if get_option('default_library') == 'static'
    _readcon_link_args = [readcon_cargo[1].full_path()]
else
    # The shared target carries its runtime search directory to consumers.
    _readcon_link_with = [readcon_cargo[0]]
endif
readcon_link_stub = custom_target(
    'readcon-link-order',
    input: readcon_cargo,
    output: 'readcon_core_link_order.h',
    command: [
        _py,
        '-c',
        'import os, sys; os.makedirs(os.path.dirname(os.path.abspath(sys.argv[1])), exist_ok=True); open(sys.argv[1], "w").write("/* orders the readcon-core cargo build before its consumers link */" + chr(10))',
        '@OUTPUT@',
    ],
)
readcon_dep = declare_dependency(
    link_args: _readcon_link_args,
    link_with: _readcon_link_with,
    sources: readcon_link_stub,
    dependencies: _rust_sys_deps,
    include_directories: _incdir,
    version: meson.project_version(),
)
meson.override_dependency('readcon-core', readcon_dep)

if get_option('with_tests')
    runtime_consumer = executable(
        'test_runtime_dependency',
        files('tests/meson-wrap/main.c'),
        dependencies: readcon_dep,
    )
    test('runtime-dependency', runtime_consumer, env: {'LD_LIBRARY_PATH': ''})
    if host_machine.system() == 'linux'
        test(
            'shared-library-identity',
            _py,
            args: [files('scripts/check_shared_library_identity.py'), readcon_cargo[0]],
            depends: readcon_cargo,
        )
    endif
    _test_env_probe = run_command(
        _py,
        '-c',
        '''import os, pathlib, subprocess, sys
root = pathlib.Path(sys.argv[1])
td = os.environ.get("CARGO_TARGET_DIR", "").strip()
td = str(root / td) if td and not pathlib.Path(td).is_absolute() else td
bd = os.environ.get("CARGO_BUILD_BUILD_DIR", "").strip()
has_nm = "0"
if sys.platform.startswith("linux"):
    sr = subprocess.run([sys.argv[2], "--print", "sysroot"], capture_output=True, text=True)
    vv = subprocess.run([sys.argv[2], "-vV"], capture_output=True, text=True)
    if sr.returncode == 0 and vv.returncode == 0:
        host = next((l[6:].strip() for l in vv.stdout.splitlines() if l.startswith("host: ")), "")
        if host and (pathlib.Path(sr.stdout.strip()) / "lib/rustlib" / host / "bin/llvm-nm").is_file():
            has_nm = "1"
print(td)
print(bd)
print(has_nm)
''',
        _msproot,
        rustc_prog.full_path(),
        check: true,
    ).stdout().split('\n')
    _user_cargo_target_dir = _test_env_probe[0].strip()
    _user_cargo_build_dir = _test_env_probe.length() > 1 ? _test_env_probe[1].strip() : ''
    _has_llvm_nm = _test_env_probe.length() > 2 and _test_env_probe[2].strip() == '1'
    _test_target_dir = _user_cargo_target_dir != '' ? _user_cargo_target_dir : (_mbproot / 'cargo-test-target')
    _test_build_dir = _user_cargo_build_dir != '' ? _user_cargo_build_dir : (_mbproot / 'cargo-workspaces' / '{workspace-path-hash}')
    _prebuild_cargo_env = {
        'CARGO_TARGET_DIR': _test_target_dir,
        'CARGO_BUILD_BUILD_DIR': _test_build_dir,
    }
    _test_cargo_env = _prebuild_cargo_env
    _test_deps = []
    if fs.is_file(_msproot / 'tests' / 'meson_test_prebuild.py')
        _prebuild_script = files('tests/meson_test_prebuild.py')
        _test_dep_probe = run_command(
            _py,
            '-c',
            '''from pathlib import Path
import sys
root = Path(sys.argv[1])
def emit(paths):
    print("|".join(p.relative_to(root).as_posix() for p in sorted(paths) if p.is_file()))
emit(root.joinpath("src").rglob("*"))
emit(root.joinpath("support").glob("*.rs"))
emit(list(root.joinpath("include").glob("*.h")) + list(root.joinpath("include").glob("*.hpp")))
emit(root.joinpath("cmake").rglob("*"))
emit(root.joinpath("tests").rglob("*.rs"))
emit(root.joinpath("examples").glob("*.rs"))
''',
            _msproot,
            check: true,
        ).stdout().split('\n')
        _test_rust_deps = files('Cargo.toml', 'Cargo.lock', 'VERSION', 'build.rs')
        if fs.is_file(_msproot / '.cargo' / 'config.toml')
            _test_rust_deps += files('.cargo/config.toml')
        endif
        if fs.is_file(_msproot / 'grammar' / 'readcon.pest')
            _test_rust_deps += files('grammar/readcon.pest')
        endif
        if fs.is_file(_msproot / 'schema' / 'ReadCon.capnp')
            _test_rust_deps += files('schema/ReadCon.capnp')
        endif
        foreach _idx : [0, 1, 2]
            if _test_dep_probe.length() > _idx and _test_dep_probe[_idx].strip() != ''
                _test_rust_deps += files(_test_dep_probe[_idx].strip().split('|'))
            endif
        endforeach

        _test_binding_deps = _test_rust_deps
        if fs.is_file(_msproot / 'fortran' / 'ReadCon' / 'src' / 'readcon.f90')
            _test_binding_deps += files('fortran/ReadCon/src/readcon.f90')
        endif
        if fs.is_file(_msproot / 'examples' / 'eon_mpi_band.cpp')
            _test_binding_deps += files('examples/eon_mpi_band.cpp')
        endif
        if fs.is_file(_msproot / 'tests' / 'c' / 'check_readcon_library.c')
            _test_binding_deps += files('tests/c/check_readcon_library.c')
        endif

        _consumer_common_deps = []
        if fs.is_file(_msproot / 'tests' / 'consumer_fixtures' / 'stage.py')
            _consumer_common_deps = files(
                'tests/consumer_fixtures/stage.py',
                'tests/consumer_fixtures/prepare.rs',
                'tests/consumer_fixtures/work.rs',
            )
        endif

        _test_tls_cdylib_deps = _test_rust_deps + _consumer_common_deps
        if fs.is_file(_msproot / 'tests' / 'cdylib_static_tls.rs')
            _test_tls_cdylib_deps += files('tests/cdylib_static_tls.rs')
        endif
        if fs.is_file(_msproot / 'tests' / 'consumer_fixtures' / 'tls.rs')
            _test_tls_cdylib_deps += files('tests/consumer_fixtures/tls.rs')
        endif

        _test_rlib_alloc_deps = _test_rust_deps + _consumer_common_deps
        if fs.is_file(_msproot / 'tests' / 'rlib_system_alloc.rs')
            _test_rlib_alloc_deps += files('tests/rlib_system_alloc.rs')
        endif
        if fs.is_file(_msproot / 'tests' / 'consumer_fixtures' / 'rlib.rs')
            _test_rlib_alloc_deps += files('tests/consumer_fixtures/rlib.rs')
        endif

        _test_staticlib_deps = _test_rust_deps + _consumer_common_deps + files('CMakeLists.txt', 'scripts/meson_cargo_build.py')
        if fs.is_file(_msproot / 'scripts' / 'libstdcxx.cmake')
            _test_staticlib_deps += files('scripts/libstdcxx.cmake')
        endif
        if fs.is_file(_msproot / 'tests' / 'staticlib_system_alloc.rs')
            _test_staticlib_deps += files('tests/staticlib_system_alloc.rs')
        endif
        if fs.is_file(_msproot / 'tests' / 'consumer_fixtures' / 'allocator.rs')
            _test_staticlib_deps += files('tests/consumer_fixtures/allocator.rs')
        endif
        if _test_dep_probe.length() > 3 and _test_dep_probe[3].strip() != ''
            _test_staticlib_deps += files(_test_dep_probe[3].strip().split('|'))
        endif

        _test_python_dlopen_deps = _test_rust_deps + _consumer_common_deps
        if fs.is_file(_msproot / 'tests' / 'python_rlib_dlopen.rs')
            _test_python_dlopen_deps += files('tests/python_rlib_dlopen.rs')
        endif
        if fs.is_file(_msproot / 'tests' / 'consumer_fixtures' / 'python.rs')
            _test_python_dlopen_deps += files('tests/consumer_fixtures/python.rs')
        endif

        _test_capi_consumer_deps = _test_rust_deps
        if fs.is_file(_msproot / 'tests' / 'capi_symbol_gate.rs')
            _test_capi_consumer_deps += files('tests/capi_symbol_gate.rs')
        endif

        _test_binaries_deps = _test_rust_deps
        foreach _idx : [4, 5]
            if _test_dep_probe.length() > _idx and _test_dep_probe[_idx].strip() != ''
                _test_binaries_deps += files(_test_dep_probe[_idx].strip().split('|'))
            endif
        endforeach

        _has_capnp = find_program('capnp', required: false).found()
        _has_mpicc = find_program('mpicc', required: false).found()
        _has_cmake = find_program('cmake', required: false).found()
        _has_cross_binding = (
            host_machine.system() != 'windows'
            and find_program('cc', required: false).found()
            and find_program('gfortran', required: false).found()
            and find_program('julia', required: false).found()
            and find_program('nm', required: false).found()
        )
        _has_cross_mpi = (
            _has_cross_binding
            and _has_mpicc
            and find_program('mpicxx', required: false).found()
            and find_program('mpifort', required: false).found()
            and find_program('mpirun', required: false).found()
        )

        if _has_cross_binding
            _test_deps += custom_target(
                'readcon-test-binding-plain',
                output: 'readcon-test-binding-plain.stamp',
                depend_files: _test_binding_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _prebuild_script,
                    'cargo-rustc',
                    '--cargo', cargo_prog.full_path(),
                    '--src-root', _msproot,
                    '--target-dir', _test_target_dir / 'binding-plain',
                    '--crate-type', 'cdylib',
                    '--profile', 'debug',
                    '--features', 'capi',
                    '--touch-artifact', 'debug/' + _cargo_shared,
                    '--stamp', '@OUTPUT@',
                ],
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
            _test_deps += custom_target(
                'readcon-test-binding-py',
                output: 'readcon-test-binding-py.stamp',
                depend_files: _test_binding_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _prebuild_script,
                    'cargo-rustc',
                    '--cargo', cargo_prog.full_path(),
                    '--src-root', _msproot,
                    '--target-dir', _test_target_dir / 'binding-py',
                    '--crate-type', 'cdylib',
                    '--profile', 'debug',
                    '--features', 'python',
                    '--touch-artifact', 'debug/' + _cargo_shared,
                    '--stamp', '@OUTPUT@',
                ],
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
        endif
        if _has_cross_mpi
            _test_deps += custom_target(
                'readcon-test-binding-mpi',
                output: 'readcon-test-binding-mpi.stamp',
                depend_files: _test_binding_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _prebuild_script,
                    'cargo-rustc',
                    '--cargo', cargo_prog.full_path(),
                    '--src-root', _msproot,
                    '--target-dir', _test_target_dir / 'binding-mpi',
                    '--crate-type', 'cdylib',
                    '--profile', 'debug',
                    '--features', 'capi,mpi',
                    '--mpicc', 'mpicc',
                    '--touch-artifact', 'debug/' + _cargo_shared,
                    '--stamp', '@OUTPUT@',
                ],
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
        endif
        if host_machine.system() != 'windows'
            _capi_gate_cmd = [
                _py,
                _prebuild_script,
                'capi-gate-matrix',
                '--cargo', cargo_prog.full_path(),
                '--src-root', _msproot,
                '--target-dir', _test_target_dir / 'capi-gate-cdylib',
                '--with-capi',
                '--with-python',
                '--stamp', '@OUTPUT@',
            ]
            if _has_capnp
                _capi_gate_cmd += ['--with-rpc']
            endif
            if _has_mpicc
                _capi_gate_cmd += ['--with-mpi']
            endif
            _test_deps += custom_target(
                'readcon-test-capi-gate',
                output: 'readcon-test-capi-gate.stamp',
                depend_files: _test_rust_deps,
                depends: [readcon_cargo],
                command: _capi_gate_cmd,
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
            _test_deps += custom_target(
                'readcon-test-capi-consumers',
                output: 'readcon-test-capi-consumers.stamp',
                depend_files: _test_capi_consumer_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _prebuild_script,
                    'capi-consumers',
                    '--cargo', cargo_prog.full_path(),
                    '--src-root', _msproot,
                    '--target-dir', _test_target_dir,
                    '--stamp', '@OUTPUT@',
                ],
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
        endif
        if host_machine.system() == 'linux' and fs.is_file(_msproot / 'tests' / 'consumer_fixtures' / 'stage.py')
            _stage_script = files('tests/consumer_fixtures/stage.py')
            _test_cargo_env += {'READCON_MESON_TEST_FIXTURES': _mbproot}
            _test_deps += custom_target(
                'readcon-test-tls-cdylib',
                output: 'cargo-test-fixture-tls-cdylib.sha256',
                depend_files: _test_tls_cdylib_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _stage_script,
                    'build',
                    '@OUTPUT@',
                    rustc_prog.full_path(),
                    'tls-cdylib',
                ],
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
            if _has_llvm_nm
                _test_deps += custom_target(
                    'readcon-test-rlib-alloc',
                    output: 'cargo-test-fixture-rlib-system-alloc.sha256',
                    depend_files: _test_rlib_alloc_deps,
                    depends: [readcon_cargo],
                    command: [
                        _py,
                        _stage_script,
                        'build',
                        '@OUTPUT@',
                        rustc_prog.full_path(),
                        'rlib-system-alloc',
                    ],
                    env: _prebuild_cargo_env,
                    console: true,
                    build_by_default: true,
                )
            endif
            _staticlib_fixtures = ['staticlib-system-alloc']
            if _has_cmake
                _staticlib_fixtures += [
                    'cmake-static-system-alloc',
                    'cmake-both-system-alloc',
                ]
            endif
            _test_deps += custom_target(
                'readcon-test-staticlib-alloc',
                output: 'cargo-test-fixture-staticlib-alloc.sha256',
                depend_files: _test_staticlib_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _stage_script,
                    'build',
                    '@OUTPUT@',
                    rustc_prog.full_path(),
                ] + _staticlib_fixtures,
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
            _test_deps += custom_target(
                'readcon-test-python-dlopen',
                output: 'cargo-test-fixture-python-rlib-dlopen.sha256',
                depend_files: _test_python_dlopen_deps,
                depends: [readcon_cargo],
                command: [
                    _py,
                    _stage_script,
                    'build',
                    '@OUTPUT@',
                    rustc_prog.full_path(),
                    'python-rlib-dlopen',
                ],
                env: _prebuild_cargo_env,
                console: true,
                build_by_default: true,
            )
        endif
        _test_deps += custom_target(
            'readcon-test-binaries',
            output: 'readcon-test-binaries.stamp',
            depend_files: _test_binaries_deps,
            depends: [readcon_cargo],
            command: [
                _py,
                _prebuild_script,
                'cargo-test-no-run',
                '--cargo', cargo_prog.full_path(),
                '--src-root', _msproot,
                '--stamp', '@OUTPUT@',
            ],
            env: _prebuild_cargo_env,
            console: true,
            build_by_default: true,
        )
    endif
    test(
        'cargo-tests',
        cargo_prog,
        args: ['test', '--manifest-path', _msproot / 'Cargo.toml', '--locked'],
        depends: _test_deps,
        env: _test_cargo_env,
        timeout: 300,
    )
    c_golden = executable(
        'test_conformance_goldens',
        files('tests/c/test_conformance_goldens.c'),
        dependencies: readcon_dep,
        include_directories: _incdir,
        build_rpath: meson.project_build_root(),
    )
    test(
        'c-conformance-goldens',
        c_golden,
        args: [_msproot],
        env: {
            'READCON_CORE_ROOT': _msproot,
            'LD_LIBRARY_PATH': meson.project_build_root(),
        },
        timeout: 120,
    )
    c_trajectory = executable(
        'test_trajectory',
        files('tests/c/test_trajectory.c'),
        dependencies: readcon_dep,
        include_directories: _incdir,
        build_rpath: meson.project_build_root(),
    )
    test(
        'c-trajectory',
        c_trajectory,
        args: [_msproot, meson.current_build_dir()],
        env: {'LD_LIBRARY_PATH': meson.project_build_root()},
        timeout: 120,
    )
    c_positions = executable(
        'test_positions',
        files('tests/c/test_positions.c'),
        dependencies: readcon_dep,
        include_directories: _incdir,
        build_rpath: meson.project_build_root(),
    )
    test(
        'c-positions',
        c_positions,
        args: [_msproot],
        env: {'LD_LIBRARY_PATH': meson.project_build_root()},
        timeout: 180,
    )
    if add_languages('cpp', required: false)
        cpp_positions = executable(
            'test_cpp_positions',
            files('tests/c/test_cpp_positions.cpp'),
            dependencies: readcon_dep,
            include_directories: _incdir,
            build_rpath: meson.project_build_root(),
        )
        test(
            'cpp-positions',
            cpp_positions,
            args: [_msproot],
            env: {'LD_LIBRARY_PATH': meson.project_build_root()},
            timeout: 180,
        )
        cpp_cell_finite = executable(
            'test_cell_finite',
            files('tests/c/test_cell_finite.cpp'),
            dependencies: readcon_dep,
            include_directories: _incdir,
            build_rpath: meson.project_build_root(),
        )
        test(
            'cpp-cell-finite',
            cpp_cell_finite,
            args: [meson.current_build_dir() / 'cell_finite_scratch'],
            env: {'LD_LIBRARY_PATH': meson.project_build_root()},
            timeout: 120,
        )
    endif
endif

if get_option('with_examples')
    subdir('examples')
endif

pkg = import('pkgconfig')
pkg.generate(
    name: 'readcon-core',
    filebase: 'readcon-core',
    description: 'CON/convel file reader and writer with FFI, Python, Julia bindings',
    version: meson.project_version(),
    # Raw `-lfoo` strings do not get `-L${libdir}`; wrap consumers then
    # fail at link with "cannot find -lreadcon_core".
    libraries: ['-L${libdir}', '-lreadcon_core'],
    url: 'https://github.com/lode-org/readcon-core',
)
