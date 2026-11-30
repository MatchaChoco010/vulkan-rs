use regex::Regex;
use std::collections::BTreeMap;
use std::path::PathBuf;
use syn::{Expr, Item, Lit, Meta};
use vulkan::vk;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Number(u64),
    Text(String),
}

#[derive(Debug)]
struct Define {
    file: String,
    name: String,
    parameters: Option<String>,
    body: String,
}

const MAKE_VERSION: &str = "VK_MAKE_VIDEO_STD_VERSION";

fn defines(file: &str, header: &str) -> Vec<Define> {
    let block_comment = Regex::new(r"(?s)/\*.*?\*/").expect("a regular expression");
    let line_comment = Regex::new(r"//[^\n]*").expect("a regular expression");
    let define =
        Regex::new(r"^\s*#\s*define\s+(\w+)(\([^)]*\))?(.*)$").expect("a regular expression");
    let header = block_comment.replace_all(header, " ");
    let header = line_comment.replace_all(&header, " ");
    let header = header.replace("\\\n", " ");
    header
        .lines()
        .filter_map(|line| define.captures(line))
        .map(|define| Define {
            file: file.to_string(),
            name: define[1].to_string(),
            parameters: define
                .get(2)
                .map(|parameters| parameters.as_str().to_string()),
            body: define[3].split_whitespace().collect::<Vec<_>>().join(" "),
        })
        .collect()
}

fn shifts_of_the_version_macro(define: &Define) -> (u32, u32) {
    let body = Regex::new(
        r"^\(\(\(\(uint32_t\)\(major\)\) << (\d+)\) \| \(\(\(uint32_t\)\(minor\)\) << (\d+)\) \| \(\(uint32_t\)\(patch\)\)\)$",
    )
    .expect("a regular expression");
    assert_eq!(
        define.parameters.as_deref(),
        Some("(major, minor, patch)"),
        "{}: the parameters of {MAKE_VERSION}",
        define.file
    );
    let shifts = body.captures(&define.body).unwrap_or_else(|| {
        panic!(
            "{}: {MAKE_VERSION} is `{}`, a form that the test does not read",
            define.file, define.body
        )
    });
    (
        shifts[1].parse().expect("a shift"),
        shifts[2].parse().expect("a shift"),
    )
}

fn header_value(defines: &BTreeMap<String, &Define>, shifts: (u32, u32), define: &Define) -> Value {
    let decimal = Regex::new(r"^(\d+)U?$").expect("a regular expression");
    let hexadecimal = Regex::new(r"^0x([0-9A-Fa-f]+)U?$").expect("a regular expression");
    let text = Regex::new(r#"^"([^"\\]*)"$"#).expect("a regular expression");
    let version = Regex::new(&format!(r"^{MAKE_VERSION}\((\d+), (\d+), (\d+)\)$"))
        .expect("a regular expression");
    let identifier = Regex::new(r"^[A-Za-z_]\w*$").expect("a regular expression");
    let body = define.body.as_str();
    if let Some(number) = decimal.captures(body) {
        return Value::Number(number[1].parse().expect("a decimal number"));
    }
    if let Some(number) = hexadecimal.captures(body) {
        return Value::Number(u64::from_str_radix(&number[1], 16).expect("a hexadecimal number"));
    }
    if let Some(string) = text.captures(body) {
        return Value::Text(string[1].to_string());
    }
    if let Some(parts) = version.captures(body) {
        let part = |index: usize| parts[index].parse::<u64>().expect("a part of a version");
        return Value::Number((part(1) << shifts.0) | (part(2) << shifts.1) | part(3));
    }
    if identifier.is_match(body)
        && let Some(other) = defines.get(body)
    {
        return header_value(defines, shifts, other);
    }
    panic!(
        "{}: `{}` is `{body}`, a form that the test does not read",
        define.file, define.name
    );
}

fn guard(define: &Define, header: &str) -> Option<&'static str> {
    if define.body != "1" {
        return None;
    }
    let stem = define.file.strip_suffix(".h").unwrap_or(&define.file);
    if define.name.ends_with("_H_") && header.contains(&format!("#ifndef {}", define.name)) {
        return Some("the include guard of the header");
    }
    let says = format!(
        "{} is a preprocessor guard. Do not pass it to API calls.",
        define.name
    );
    if define.name == stem && header.contains(&says) {
        return Some("a preprocessor guard, which the header says not to pass to API calls");
    }
    None
}

struct Binding {
    ident: String,
    expression: Expr,
}

fn aliases(attributes: &[syn::Attribute]) -> Vec<String> {
    let mut names = Vec::new();
    for attribute in attributes.iter().filter(|a| a.path().is_ident("doc")) {
        if let Meta::List(list) = &attribute.meta {
            let _ = list.parse_nested_meta(|nested| {
                if nested.path.is_ident("alias") {
                    names.push(nested.value()?.parse::<syn::LitStr>()?.value());
                }
                Ok(())
            });
        }
    }
    names
}

fn bindings() -> (BTreeMap<String, Binding>, BTreeMap<String, String>) {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/vk/generated");
    let mut by_ident = BTreeMap::new();
    let mut ident_of_alias = BTreeMap::new();
    let mut files = std::fs::read_dir(&directory)
        .expect("the generated sources")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .collect::<Vec<_>>();
    files.sort();
    for path in files {
        let source = std::fs::read_to_string(&path).expect("a generated source");
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("{error}"));
        for item in file.items {
            let Item::Const(constant) = item else {
                continue;
            };
            let ident = constant.ident.to_string();
            for alias in aliases(&constant.attrs) {
                ident_of_alias.insert(alias, ident.clone());
            }
            by_ident.insert(
                ident.clone(),
                Binding {
                    ident,
                    expression: *constant.expr,
                },
            );
        }
    }
    (by_ident, ident_of_alias)
}

fn binding_value(
    bindings: &BTreeMap<String, Binding>,
    shifts: (u32, u32),
    binding: &Binding,
) -> Option<Value> {
    match &binding.expression {
        Expr::Lit(literal) => match &literal.lit {
            Lit::Int(integer) => Some(Value::Number(integer.base10_parse().ok()?)),
            Lit::CStr(string) => Some(Value::Text(string.value().into_string().ok()?)),
            _ => None,
        },
        Expr::Path(path) => {
            let other = bindings.get(&path.path.get_ident()?.to_string())?;
            binding_value(bindings, shifts, other)
        }
        Expr::Call(call) => {
            let Expr::Path(function) = &*call.func else {
                return None;
            };
            if !function.path.is_ident("make_video_std_version") || call.args.len() != 3 {
                return None;
            }
            let parts = call
                .args
                .iter()
                .map(|argument| match argument {
                    Expr::Lit(literal) => match &literal.lit {
                        Lit::Int(integer) => integer.base10_parse::<u64>().ok(),
                        _ => None,
                    },
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Value::Number(
                (parts[0] << shifts.0) | (parts[1] << shifts.1) | parts[2],
            ))
        }
        _ => None,
    }
}

fn headers() -> Result<Vec<(String, String)>, String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let directory = manifest_dir.join("../../third_party/vulkan/include/vk_video");
    let entries = std::fs::read_dir(&directory).map_err(|error| {
        format!(
            "{} cannot be read ({error}); run `git submodule update --init`",
            directory.display()
        )
    })?;
    let mut headers = Vec::new();
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().is_some_and(|extension| extension == "h") {
            let file = path.file_name().expect("a file name").to_string_lossy();
            let text = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
            headers.push((file.into_owned(), text));
        }
    }
    headers.sort();
    Ok(headers)
}

#[test]
fn every_define_of_the_video_headers_is_in_the_bindings_with_its_value() {
    let headers = match headers() {
        Ok(headers) => headers,
        Err(reason) => {
            assert!(
                std::env::var_os("VULKAN_RS_REQUIRE_LAYOUT_TEST").is_none(),
                "the test of the defines of the Vulkan Video headers is required but cannot run: {reason}"
            );
            eprintln!("skipping the test of the defines of the Vulkan Video headers: {reason}");
            return;
        }
    };
    let all = headers
        .iter()
        .flat_map(|(file, header)| defines(file, header))
        .collect::<Vec<_>>();
    let mut by_name = BTreeMap::new();
    for define in &all {
        let earlier = by_name.insert(define.name.clone(), define);
        assert!(
            earlier.is_none(),
            "`{}` is defined in {} and in {}",
            define.name,
            define.file,
            earlier.map_or("", |earlier| earlier.file.as_str())
        );
    }
    let make_version = by_name
        .get(MAKE_VERSION)
        .unwrap_or_else(|| panic!("the headers define no {MAKE_VERSION}"));
    let shifts = shifts_of_the_version_macro(make_version);
    for (major, minor, patch) in [
        (0, 0, 0),
        (1, 0, 0),
        (1, 2, 3),
        (1023, 1023, 4095),
        (1, 1023, 0x3fff),
        (3, 0x400, 1),
    ] {
        assert_eq!(
            u64::from(vk::make_video_std_version(major, minor, patch)),
            (u64::from(major) << shifts.0) | (u64::from(minor) << shifts.1) | u64::from(patch),
            "vk::make_video_std_version({major}, {minor}, {patch}) is not {MAKE_VERSION}"
        );
    }
    let api_version = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/vk/api_version.rs"),
    )
    .expect("the source of make_video_std_version");
    assert!(
        api_version.contains(&format!(
            "#[doc(alias = \"{MAKE_VERSION}\")]\npub const fn make_video_std_version("
        )),
        "make_video_std_version carries the alias {MAKE_VERSION}"
    );

    let (bindings, ident_of_alias) = bindings();
    let mut kinds = BTreeMap::<&str, usize>::new();
    let mut failures = Vec::new();
    for define in &all {
        let header = &headers
            .iter()
            .find(|(file, _)| *file == define.file)
            .expect("the header of a define")
            .1;
        if define.parameters.is_some() {
            assert_eq!(
                define.name, MAKE_VERSION,
                "{}: a function-like macro that the test does not read",
                define.file
            );
            *kinds
                .entry("the function-like macro, vk::make_video_std_version")
                .or_default() += 1;
            continue;
        }
        if let Some(reason) = guard(define, header) {
            *kinds.entry(reason).or_default() += 1;
            continue;
        }
        let expected = header_value(&by_name, shifts, define);
        let rust_name = define.name.strip_prefix("VK_").unwrap_or(&define.name);
        let ident = ident_of_alias
            .get(&define.name)
            .map_or(rust_name, String::as_str);
        let Some(binding) = bindings.get(ident) else {
            failures.push(format!(
                "{}: `{}` ({expected:?}) has no constant in the bindings",
                define.file, define.name
            ));
            continue;
        };
        let actual = binding_value(&bindings, shifts, binding);
        if actual.as_ref() != Some(&expected) {
            failures.push(format!(
                "{}: `{}` is {expected:?}, but the constant `{}` of the bindings is {actual:?}",
                define.file, define.name, binding.ident
            ));
            continue;
        }
        let kind = match (&expected, define.name.starts_with("STD_VIDEO_")) {
            (Value::Number(_), true) => "a number of a codec",
            (Value::Number(_), false) => "a version or a specification version of a header",
            (Value::Text(_), _) => "the name of a header",
        };
        *kinds.entry(kind).or_default() += 1;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(
        kinds,
        BTreeMap::from([
            ("a number of a codec", 62),
            ("a version or a specification version of a header", 14),
            ("the name of a header", 7),
            ("the function-like macro, vk::make_video_std_version", 1),
            ("the include guard of the header", 12),
            (
                "a preprocessor guard, which the header says not to pass to API calls",
                12
            ),
        ]),
        "the defines of the headers under vk_video"
    );
}

fn call(expression: &Expr) -> Option<(String, Vec<String>)> {
    let Expr::Call(call) = expression else {
        return None;
    };
    let path = |expression: &Expr| match expression {
        Expr::Path(path) => Some(
            path.path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>()
                .join("::"),
        ),
        _ => None,
    };
    let arguments = call.args.iter().map(path).collect::<Option<Vec<_>>>()?;
    Some((path(&call.func)?, arguments))
}

#[test]
fn the_properties_of_each_header_are_its_name_and_its_specification_version() {
    let headers = match headers() {
        Ok(headers) => headers,
        Err(reason) => {
            assert!(
                std::env::var_os("VULKAN_RS_REQUIRE_LAYOUT_TEST").is_none(),
                "the test of the defines of the Vulkan Video headers is required but cannot run: {reason}"
            );
            return;
        }
    };
    let (bindings, ident_of_alias) = bindings();
    let mut checked = 0;
    for define in headers
        .iter()
        .flat_map(|(file, header)| defines(file, header))
    {
        let Some(prefix) = define.name.strip_suffix("_EXTENSION_NAME") else {
            continue;
        };
        let ident = |alias: &str| {
            ident_of_alias
                .get(alias)
                .unwrap_or_else(|| panic!("no constant of the bindings is `{alias}`"))
                .clone()
        };
        let name = ident(&define.name);
        let spec_version = ident(&format!("{prefix}_SPEC_VERSION"));
        let properties = format!(
            "{}_PROPERTIES",
            name.strip_suffix("_NAME")
                .expect("a name constant ends in _NAME")
        );
        let binding = bindings
            .get(&properties)
            .unwrap_or_else(|| panic!("{}: the bindings have no `{properties}`", define.file));
        assert_eq!(
            call(&binding.expression),
            Some((
                "ExtensionProperties::new".to_string(),
                vec![name.clone(), spec_version.clone()]
            )),
            "{}: `{properties}` is made from the name and the specification version of its header",
            define.file
        );
        checked += 1;
    }
    assert_eq!(checked, 7, "the headers with a name");
}

#[test]
fn the_properties_of_a_header_hold_its_name_and_specification_version() {
    let properties = vk::STD_VULKAN_VIDEO_CODEC_H265_ENCODE_PROPERTIES;
    assert_eq!(
        properties.extension_name_as_c_str(),
        Ok(vk::STD_VULKAN_VIDEO_CODEC_H265_ENCODE_NAME)
    );
    assert_eq!(
        properties.spec_version,
        vk::STD_VULKAN_VIDEO_CODEC_H265_ENCODE_SPEC_VERSION
    );
    let longest = std::ffi::CString::new(vec![b'a'; vk::MAX_EXTENSION_NAME_SIZE - 1])
        .expect("a name without NUL");
    let longest = longest.as_c_str();
    let filled = vk::ExtensionProperties::new(longest, 3);
    assert_eq!(filled.spec_version, 3);
    assert_eq!(filled.extension_name_as_c_str(), Ok(longest));
    assert_eq!(filled.extension_name[vk::MAX_EXTENSION_NAME_SIZE - 1], 0);
    let too_long = std::panic::catch_unwind(|| {
        let name = std::ffi::CString::new(vec![b'a'; vk::MAX_EXTENSION_NAME_SIZE])
            .expect("a name without NUL");
        vk::ExtensionProperties::new(&name, 1)
    });
    assert!(
        too_long.is_err(),
        "a name without room for its NUL is refused"
    );
}
