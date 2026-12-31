use super::*;

fn base_context() -> TemplateContext {
    let mut context = TemplateContext::new();
    context.set_config("sitelink", "https://example.test/");
    context.set_config("freeleech", true);
    context.set_config("exclude_scene", false);
    context.keywords = "big buck bunny".to_owned();
    context.set_query("Q", "big buck bunny");
    context.set_query("Keywords", "big buck bunny");
    context.set_query("Type", "movie");
    context.set_query("IMDBID", "tt1234567");
    context.set_query("Year", "2026");
    context.categories = vec!["tv".to_owned(), "movies".to_owned()];
    context.set_result("title", "Example Release 1080p");
    context.set_result("_dovi", "True");
    context.set_result("genre", "Action");
    context.today = Today::new("2026");
    context
}

fn render(source: &str, context: &TemplateContext) -> String {
    Template::parse(source)
        .expect("template should parse")
        .render(context)
        .expect("template should render")
}

fn parse_error(source: &str) -> TemplateError {
    Template::parse(source).expect_err("template should fail to parse")
}

#[test]
fn variables_render_their_values() {
    let context = base_context();
    assert_eq!(
        render("{{ .Config.sitelink }}", &context),
        "https://example.test/"
    );
    assert_eq!(render("{{ .Keywords }}", &context), "big buck bunny");
    assert_eq!(render("{{ .Query.IMDBID }}", &context), "tt1234567");
    assert_eq!(
        render("{{ .Result.title }}", &context),
        "Example Release 1080p"
    );
    assert_eq!(render("{{ .Today.Year }}", &context), "2026");
    assert_eq!(render("{{ .True }}", &context), "True");
    assert_eq!(render("{{ .False }}", &context), "");
}

#[test]
fn variables_without_spaces_and_with_hyphens_parse() {
    let mut context = base_context();
    context.set_config("api-url", "api.example.test");
    context.set_config("2fa_code", "123456");
    context.set_result("_1080p", "yes");
    assert_eq!(render("{{.Config.api-url}}", &context), "api.example.test");
    assert_eq!(render("{{.Config.2fa_code}}", &context), "123456");
    assert_eq!(render("{{.Result._1080p}}", &context), "yes");
    assert_eq!(render("{{.Result.description_text}}", &context), "");
}

#[test]
fn missing_variables_render_empty() {
    let context = base_context();
    assert_eq!(render("{{ .Config.missing }}", &context), "");
    assert_eq!(render("{{ .Query.missing }}", &context), "");
    assert_eq!(render("{{ .Result.missing }}", &context), "");
    assert_eq!(render("{{ .Unknown.field }}", &context), "");
}

#[test]
fn download_uri_variables_render() {
    let mut context = base_context();
    context.download_uri = Some(
        DownloadUri::parse("https://example.test/info/download-torrent-42?id=abc&x=1")
            .expect("valid URL"),
    );
    assert_eq!(
        render("{{ .DownloadUri.AbsoluteUri }}", &context),
        "https://example.test/info/download-torrent-42?id=abc&x=1"
    );
    assert_eq!(
        render("{{ .DownloadUri.AbsolutePath }}", &context),
        "/info/download-torrent-42"
    );
    assert_eq!(render("{{ .DownloadUri.Scheme }}", &context), "https");
    assert_eq!(render("{{ .DownloadUri.Host }}", &context), "example.test");
    assert_eq!(render("{{ .DownloadUri.Port }}", &context), "443");
    assert_eq!(
        render("{{ .DownloadUri.PathAndQuery }}", &context),
        "/info/download-torrent-42?id=abc&x=1"
    );
    assert_eq!(render("{{ .DownloadUri.Query }}", &context), "?id=abc&x=1");
    assert_eq!(render("{{ .DownloadUri.Query.id }}", &context), "abc");
    assert_eq!(
        render(
            r#"{{ re_replace .DownloadUri.PathAndQuery ".*download-torrent-(\d+).*" "$1"}}"#,
            &context
        ),
        "42"
    );
}

#[test]
fn invalid_download_uri_is_rejected() {
    assert!(DownloadUri::parse("not a url").is_err());
}

#[test]
fn download_uri_without_query_has_empty_query_fields() {
    let uri = DownloadUri::parse("https://example.test/path").expect("valid URL");
    let mut context = base_context();
    context.download_uri = Some(uri);
    assert_eq!(render("{{ .DownloadUri.Query }}", &context), "");
    assert_eq!(render("{{ .DownloadUri.PathAndQuery }}", &context), "/path");
    assert_eq!(render("{{ .DownloadUri.Query.id }}", &context), "");
    assert_eq!(render("{{ .DownloadUri.Port }}", &context), "443");
}

#[test]
fn if_else_matches_prowlarr_fixture() {
    let context = base_context();
    assert_eq!(render("{{if .False }}0{{else}}1{{end}}", &context), "1");
    assert_eq!(render("{{if .True }}0{{else}}1{{end}}", &context), "0");
    assert_eq!(
        render(
            "{{ if .Config.freeleech }}free{{ else }}paid{{ end }}",
            &context
        ),
        "free"
    );
    assert_eq!(
        render("{{ if .Config.exclude_scene }}excluded{{ end }}", &context),
        ""
    );
}

#[test]
fn if_uses_prowlarr_truthiness() {
    let mut context = base_context();
    context.keywords = "   ".to_owned();
    assert_eq!(
        render("{{ if .Keywords }}yes{{ else }}no{{ end }}", &context),
        "no"
    );
    context.keywords = "0".to_owned();
    assert_eq!(
        render("{{ if .Keywords }}yes{{ else }}no{{ end }}", &context),
        "yes"
    );
    context.categories.clear();
    assert_eq!(
        render("{{ if .Categories }}yes{{ else }}no{{ end }}", &context),
        "no"
    );
    context.categories.push("1".to_owned());
    assert_eq!(
        render("{{ if .Categories }}yes{{ else }}no{{ end }}", &context),
        "yes"
    );
}

#[test]
fn if_conditions_support_nested_functions() {
    let context = base_context();
    assert_eq!(
        render(
            r#"{{ if and .Keywords (or (eq .Query.Type "movie") (eq .Query.Type "tvsearch")) }}movie{{ else }}other{{ end }}"#,
            &context
        ),
        "movie"
    );
    assert_eq!(
        render(
            r#"{{ if and (.Config.add_hybrid_features_to_filename) (eq .Result._dovi "True") }}HDR{{ else }}none{{ end }}"#,
            &context
        ),
        "none"
    );
    assert_eq!(
        render(
            r#"{{ if and (eq .Query.IMDBID .False) (eq .Query.DoubanID .False) }}none{{ else }}id{{ end }}"#,
            &context
        ),
        "id"
    );
}

#[test]
fn range_matches_prowlarr_fixtures() {
    let context = base_context();
    assert_eq!(
        render("{{ range .Categories}}&categories[]={{.}}{{end}}", &context),
        "&categories[]=tv&categories[]=movies"
    );
    assert_eq!(
        render(
            "{{ range $i, $e := .Categories}}&categories[{{$i}}]={{.}}{{end}}",
            &context
        ),
        "&categories[0]=tv&categories[1]=movies"
    );
    assert_eq!(
        render(
            "{{ range $index, $element := .Categories}}&categories[{{$index}}]={{.}}+postIndex[{{$index}}]{{end}}",
            &context
        ),
        "&categories[0]=tv+postIndex[0]&categories[1]=movies+postIndex[1]"
    );
    assert_eq!(
        render(
            "{{ range $element := .Categories}}[{{$element}}]{{end}}",
            &context
        ),
        "[tv][movies]"
    );
}

#[test]
fn range_with_empty_list_renders_nothing() {
    let mut context = base_context();
    context.categories.clear();
    assert_eq!(
        render(
            "{{ range .Categories }}&categories[]={{.}}{{end}}",
            &context
        ),
        ""
    );
    assert_eq!(
        render(
            "{{ if .Categories }}{{ range .Categories }}x{{end}}{{ else }}empty{{ end }}",
            &context
        ),
        "empty"
    );
}

#[test]
fn range_with_null_list_renders_nothing() {
    let context = base_context();
    assert_eq!(render("{{ range .Result.missing }}x{{end}}", &context), "");
}

#[test]
fn range_body_supports_conditionals() {
    let context = base_context();
    assert_eq!(
        render(
            "{{ range .Categories }}{{ if eq . \"tv\" }}T{{ else }}M{{ end }}{{ end }}",
            &context
        ),
        "TM"
    );
}

#[test]
fn and_returns_first_false_or_last_value() {
    let mut context = base_context();
    assert_eq!(
        render("{{ and .Config.freeleech .Keywords }}", &context),
        "big buck bunny"
    );
    assert_eq!(
        render("{{ and .Config.exclude_scene .Keywords }}", &context),
        ""
    );
    assert_eq!(
        render("{{ and .Keywords .Config.exclude_scene }}", &context),
        ""
    );
    context.keywords = String::new();
    assert_eq!(
        render("{{ and .Keywords .Config.freeleech }}", &context),
        ""
    );
    assert_eq!(render("{{ and .Config.freeleech }}", &context), "True");
}

#[test]
fn or_returns_first_true_or_last_value() {
    let mut context = base_context();
    assert_eq!(
        render("{{ or .Config.exclude_scene .Keywords }}", &context),
        "big buck bunny"
    );
    assert_eq!(render("{{ or .Query.Artist .Query.Album }}", &context), "");
    context.set_query("Album", "Album");
    assert_eq!(
        render("{{ or .Query.Artist .Query.Album }}", &context),
        "Album"
    );
    assert_eq!(
        render("{{ or (.Query.Artist) (.Query.Album) }}", &context),
        "Album"
    );
    context.keywords = String::new();
    assert_eq!(
        render("{{ or .Keywords .Config.exclude_scene }}", &context),
        ""
    );
}

#[test]
fn eq_and_ne_compare_strings_and_absent_values() {
    let mut context = base_context();
    assert_eq!(render(r#"{{ eq .Result._dovi "True" }}"#, &context), "True");
    assert_eq!(render(r#"{{ eq .Result._dovi "False" }}"#, &context), "");
    assert_eq!(
        render(r#"{{ ne .Config.sitelink "score" }}"#, &context),
        "True"
    );
    assert_eq!(render(r#"{{ ne .Result._dovi "True" }}"#, &context), "");
    assert_eq!(render("{{ eq .Query.DoubanID .False }}", &context), "True");
    assert_eq!(render("{{ ne .Query.IMDBID .False }}", &context), "True");
    assert_eq!(render(r#"{{ eq .Query.DoubanID "" }}"#, &context), "");
    assert_eq!(render("{{ eq .True .False }}", &context), "");
    context.set_query("Type", "tvsearch");
    assert_eq!(
        render(
            r#"{{ if or (eq .Query.Type "movie") (eq .Query.Type "tvsearch") }}yes{{ end }}"#,
            &context
        ),
        "yes"
    );
}

#[test]
fn join_matches_prowlarr_fixtures() {
    let mut context = base_context();
    assert_eq!(
        render(r#"{{ join .Categories ", " }}"#, &context),
        "tv, movies"
    );
    assert_eq!(
        render(r#"{{ join .Categories "," }}"#, &context),
        "tv,movies"
    );
    assert_eq!(render(r#"{{ join .Categories "" }}"#, &context), "tvmovies");
    assert_eq!(
        render(r#"{{ join .Categories " OR " }}"#, &context),
        "tv OR movies"
    );
    context.categories.clear();
    assert_eq!(render(r#"{{ join .Categories ", " }}"#, &context), "");
    context.set_result("tags", Value::List(vec!["a".to_owned(), "b".to_owned()]));
    assert_eq!(render(r#"{{ join .Result.tags "-" }}"#, &context), "a-b");
}

#[test]
fn re_replace_matches_prowlarr_fixtures() {
    let context = base_context();
    assert_eq!(
        render(
            r#"{{ re_replace .Query.Keywords "[^a-zA-Z0-9]+" "%" }}"#,
            &context
        ),
        "big%buck%bunny"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "(.).*" "$1" }}"#, &context),
        "b"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "[\s]+" "+" }}"#, &context),
        "big+buck+bunny"
    );
    assert_eq!(
        render(
            r#"{{ re_replace .Keywords "\b0(\d{1})\b" "$1" }}"#,
            &context
        ),
        "big buck bunny"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "missing" "x" }}"#, &context),
        "big buck bunny"
    );
}

#[test]
fn re_replace_handles_empty_input_and_capture_expansion() {
    let mut context = base_context();
    context.keywords = String::new();
    assert_eq!(
        render(r#"{{ re_replace .Keywords "\s+" "-" }}"#, &context),
        ""
    );
    context.keywords = "07 agents".to_owned();
    assert_eq!(
        render(
            r#"{{ re_replace .Keywords "\b0(\d{1})\b" "$1" }}"#,
            &context
        ),
        "7 agents"
    );
    context.keywords = "abc".to_owned();
    assert_eq!(
        render(r#"{{ re_replace .Keywords "(?<=a)b" "X" }}"#, &context),
        "aXc"
    );
}

#[test]
fn re_replace_errors_on_bad_or_expensive_patterns() {
    let context = base_context();
    let template = Template::parse(r#"{{ re_replace .Keywords "(" "" }}"#).expect("parses");
    let error = template.render(&context).expect_err("invalid pattern");
    assert!(
        error.reason.contains("invalid `re_replace` pattern"),
        "{error}"
    );

    let long_pattern = "a".repeat(MAX_TEMPLATE_REGEX_BYTES + 1);
    let source = format!(r#"{{{{ re_replace .Keywords "{long_pattern}" "" }}}}"#);
    let template = Template::parse(&source).expect("parses");
    let error = template.render(&context).expect_err("pattern too large");
    assert!(error.reason.contains("4096"), "{error}");
}

#[test]
fn re_replace_stops_at_regex_backtrack_limit() {
    let mut context = base_context();
    context.keywords = format!("{}y", "x".repeat(30));
    let template =
        Template::parse(r#"{{ re_replace .Keywords "(x+x+)+(?>y)z" "x" }}"#).expect("parses");
    let error = template.render(&context).expect_err("backtrack limit");
    assert!(error.reason.contains("`re_replace` failed"), "{error}");
}

#[test]
fn string_literals_inside_actions_keep_regex_escapes() {
    let context = base_context();
    assert_eq!(
        render(r#"{{ re_replace .Keywords "[\s]+" "-" }}"#, &context),
        "big-buck-bunny"
    );
}

#[test]
fn nested_interpolation_matches_prowlarr_97d_template() {
    let source = r#"{{ if eq "x{{ join .Categories "," }}" "x" }}0_0{{ else }}{{ end }}{{ if eq "x{{ join .Categories "," }}" "x{{ join .Categories "" }}" }}{{ join .Categories "," }}{{ else }}0_0{{ end }}"#;
    let mut context = base_context();
    assert_eq!(render(source, &context), "0_0");
    context.categories = vec!["1".to_owned()];
    assert_eq!(render(source, &context), "1");
    context.categories = vec!["1".to_owned(), "2".to_owned()];
    assert_eq!(render(source, &context), "0_0");
    context.categories.clear();
    assert_eq!(render(source, &context), "0_0");
}

#[test]
fn representative_pinned_templates_parse() {
    let templates = [
        r#"{{ if .Config.freeleech }}:has(img[src$="/freedownload.gif"]){{ else }}{{ end }}"#,
        r#"{{ if .Categories }}{{ range .Categories }}f[]={{.}}&{{end}}{{ else }}f[]=-1{{ end }}"#,
        r#"{{ if and (and (eq .Result.category_group_id "1") (ne .Result.title_has_movie_ova "YES")) (and (eq .Result.title_has_season "NULL") (eq .Result.title_has_episode "NULL")) }}x{{ end }}"#,
        r#"{{ if or (eq .Result._vf2 "True") (or (eq .Result._vff "True") (or (eq .Result._vfq "True") (or (eq .Result._vfi "True") (eq .Result._vf "True")))) }}x{{ end }}"#,
        r#"{{ range .Categories }}分类:`{{.}}` {{end}}{{ if .Query.IMDBID }}imdb{{ .Query.IMDBIDShort }}{{ else }}{{ .Keywords }}{{ end }}"#,
        r#"torrents/browse/list{{ if .Categories }}/categories/{{ join .Categories "," }}{{ else }}{{ end }}{{ if .Query.IMDBID }}imdbID/{{ .Query.IMDBID }}/{{ else }}exact/1/query/{{ .Keywords }}/{{ end }}"#,
        r#"{{ if .Keywords }}{{ re_replace .Keywords "\s+" "-" }}{{ else }}ts{{ end }}"#,
        r#"{{ range .Categories }}kat[]={{.}}&{{end}}{{ .Config.sort }}={{ .Config.type }}"#,
    ];
    for source in templates {
        assert!(
            Template::parse(source).is_ok(),
            "template should parse: {source}"
        );
    }
}

#[test]
fn values_from_context_are_never_parsed_as_templates() {
    let mut context = base_context();
    context.set_config("secret", "s3cr3t");
    context.set_result("title", "{{ .Config.secret }}");
    context.keywords = "{{ .Config.secret }}".to_owned();
    assert_eq!(
        render("{{ .Result.title }}", &context),
        "{{ .Config.secret }}"
    );
    assert_eq!(render("{{ .Keywords }}", &context), "{{ .Config.secret }}");
    context.set_result("title", "{{ unclosed");
    assert_eq!(render("{{ .Result.title }}", &context), "{{ unclosed");
}

#[test]
fn url_escaping_encodes_substituted_values_only() {
    let context = base_context();
    let source = r#"search/{{ .Keywords }}?cat={{ join .Categories "," }}&x=1"#;
    let template = Template::parse(source).expect("parses");
    assert_eq!(
        template.render(&context).expect("renders"),
        "search/big buck bunny?cat=tv,movies&x=1"
    );
    assert_eq!(
        template
            .render_with(&context, Escape::Url)
            .expect("renders"),
        "search/big+buck+bunny?cat=tv%2Cmovies&x=1"
    );
    assert_eq!(
        template
            .render_with(&context, Escape::UrlPath)
            .expect("renders"),
        "search/big%20buck%20bunny?cat=tv%2Cmovies&x=1"
    );
}

#[test]
fn url_escaping_applies_to_range_items() {
    let mut context = base_context();
    context.categories = vec!["a b".to_owned(), "c+d".to_owned()];
    let template = Template::parse("{{ range .Categories }}c={{.}}&{{end}}").expect("parses");
    assert_eq!(
        template
            .render_with(&context, Escape::UrlPath)
            .expect("renders"),
        "c=a%20b&c=c%2Bd&"
    );
}

#[test]
fn url_path_escape_rewrites_literal_plus_like_prowlarr() {
    let context = base_context();
    let template = Template::parse("a+b/{{ .Keywords }}").expect("parses");
    assert_eq!(
        template
            .render_with(&context, Escape::UrlPath)
            .expect("renders"),
        "a%20b/big%20buck%20bunny"
    );
}

#[test]
fn url_encode_matches_web_utility_url_encode() {
    assert_eq!(
        url_encode("a b+c/d?e=f&g~h*i'j(k)l!m.n_o-p"),
        "a+b%2Bc%2Fd%3Fe%3Df%26g%7Eh*i%27j(k)l!m.n_o-p"
    );
    assert_eq!(url_encode("héllo"), "h%C3%A9llo");
    assert_eq!(url_encode(""), "");
}

#[test]
fn source_size_limit_is_enforced() {
    let action = "{{ .Keywords }}";
    let source = format!("{}{action}", "a".repeat(MAX_TEMPLATE_BYTES));
    let error = parse_error(&source);
    assert!(error.reason.contains("16384"), "{error}");
    assert_eq!(error.offset, None);

    let source = format!("{}{action}", "a".repeat(MAX_TEMPLATE_BYTES - action.len()));
    assert!(Template::parse(&source).is_ok());
}

#[test]
fn output_size_limit_is_enforced() {
    let mut context = base_context();
    context.keywords = "a".repeat(MAX_TEMPLATE_OUTPUT_BYTES);
    let template = Template::parse("{{ .Keywords }}").expect("parses");
    assert_eq!(
        template.render(&context).expect("renders").len(),
        MAX_TEMPLATE_OUTPUT_BYTES
    );
    context.keywords.push('a');
    let error = template.render(&context).expect_err("output too large");
    assert!(error.reason.contains("65536"), "{error}");
}

#[test]
fn output_size_limit_counts_escaped_bytes() {
    let mut context = base_context();
    context.keywords = "/".repeat(MAX_TEMPLATE_OUTPUT_BYTES / 3 + 1);
    let template = Template::parse("{{ .Keywords }}").expect("parses");
    let error = template
        .render_with(&context, Escape::Url)
        .expect_err("escaped output too large");
    assert!(error.reason.contains("65536"), "{error}");
}

#[test]
fn join_and_interpolation_respect_value_limit() {
    let mut context = base_context();
    context.categories = vec!["a".repeat(40_000), "b".repeat(40_000)];
    let template = Template::parse(r#"{{ join .Categories "," }}"#).expect("parses");
    let error = template.render(&context).expect_err("join too large");
    assert!(error.reason.contains("65536"), "{error}");

    let template = Template::parse(r#"{{ "x{{ join .Categories "," }}" }}"#).expect("parses");
    let error = template
        .render(&context)
        .expect_err("interpolation too large");
    assert!(error.reason.contains("65536"), "{error}");
}

#[test]
fn range_iteration_limit_is_enforced() {
    let mut context = base_context();
    context.categories = (0..MAX_TEMPLATE_RANGE_ITERATIONS)
        .map(|index| index.to_string())
        .collect();
    let template = Template::parse("{{ range .Categories }}{{end}}").expect("parses");
    assert_eq!(template.render(&context).expect("renders"), "");

    context.categories.push("1000".to_owned());
    let error = template.render(&context).expect_err("too many iterations");
    assert!(error.reason.contains("1000 range iteration"), "{error}");
}

#[test]
fn step_limit_is_enforced() {
    let mut context = base_context();
    context.categories = vec!["x".to_owned(); MAX_TEMPLATE_RANGE_ITERATIONS];
    let body = "{{.}}".repeat(11);
    let source = format!("{{{{ range .Categories }}}}{body}{{{{ end }}}}");
    let template = Template::parse(&source).expect("parses");
    let error = template.render(&context).expect_err("too many steps");
    assert!(error.reason.contains("10000 step"), "{error}");
}

#[test]
fn nesting_depth_limit_is_enforced() {
    let allowed = format!(
        "{}x{}",
        "{{ if .True }}".repeat(MAX_TEMPLATE_NESTING),
        "{{ end }}".repeat(MAX_TEMPLATE_NESTING)
    );
    let context = base_context();
    assert_eq!(render(&allowed, &context), "x");

    let denied = format!(
        "{}x{}",
        "{{ if .True }}".repeat(MAX_TEMPLATE_NESTING + 1),
        "{{ end }}".repeat(MAX_TEMPLATE_NESTING + 1)
    );
    let error = parse_error(&denied);
    assert!(error.reason.contains("32 level"), "{error}");
}

#[test]
fn expression_nesting_depth_limit_is_enforced() {
    let source = format!(
        "{{{{ {} .True {} }}}}",
        "(".repeat(MAX_TEMPLATE_NESTING + 1),
        ")".repeat(MAX_TEMPLATE_NESTING + 1)
    );
    let error = parse_error(&source);
    assert!(error.reason.contains("32 level"), "{error}");
}

#[test]
fn parse_errors_name_the_problem() {
    let template = Template::parse("{{ .Keywords }}").expect("parses");
    assert_eq!(template.source(), "{{ .Keywords }}");

    let error = parse_error("{{ .Keywords");
    assert!(error.reason.contains("expected `}}`"), "{error}");
    assert_eq!(error.offset, Some(12));
    assert!(
        error.to_string().starts_with("template error at byte 12: "),
        "{error}"
    );

    let error = parse_error("{{ }}");
    assert!(error.reason.contains("empty action"), "{error}");

    let error = parse_error("{{");
    assert!(error.reason.contains("unclosed action"), "{error}");

    let error = parse_error("{{ if .True }}x");
    assert!(error.reason.contains("unclosed `if`"), "{error}");

    let error = parse_error("{{ range .Categories }}x");
    assert!(error.reason.contains("unclosed `range`"), "{error}");

    let error = parse_error("{{ else }}");
    assert!(error.reason.contains("unexpected `else`"), "{error}");

    let error = parse_error("{{ end }}");
    assert!(error.reason.contains("unexpected `end`"), "{error}");

    let error = parse_error("{{ not .Keywords }}");
    assert!(error.reason.contains("unknown function `not`"), "{error}");

    let error = parse_error("{{ join .Categories }}");
    assert!(error.reason.contains("`join` needs"), "{error}");

    let error = parse_error("{{ eq .True }}");
    assert!(error.reason.contains("`eq` needs"), "{error}");

    let error = parse_error(r#"{{ "unterminated }}"#);
    assert!(error.reason.contains("unterminated string"), "{error}");

    let error = parse_error("{{ and eq .True \"True\" }}");
    assert!(error.reason.contains("parentheses"), "{error}");

    let error = parse_error("{{ .A .B }}");
    assert!(
        error.reason.contains("unexpected token after expression"),
        "{error}"
    );

    let error = parse_error("{{ 1 }}");
    assert!(error.reason.contains("unexpected character"), "{error}");

    let error = parse_error("{{ () }}");
    assert!(error.reason.contains("expected expression"), "{error}");

    let error = parse_error("{{ range $i .Categories }}x{{ end }}");
    assert!(error.reason.contains("`:=`"), "{error}");

    let error = parse_error("{{ range $, $e := .Categories }}x{{ end }}");
    assert!(error.reason.contains("empty loop variable"), "{error}");

    let error = parse_error("{{ if .True }}x{{ else if .False }}y{{ end }}");
    assert!(error.reason.contains("expected `}}`"), "{error}");
}

#[test]
fn type_errors_are_reported() {
    let context = base_context();
    let template = Template::parse(r#"{{ join .Keywords "," }}"#).expect("parses");
    let error = template.render(&context).expect_err("join needs a list");
    assert!(error.reason.contains("`join` expects a list"), "{error}");

    let template = Template::parse("{{ range .Keywords }}x{{end}}").expect("parses");
    let error = template.render(&context).expect_err("range needs a list");
    assert!(error.reason.contains("range expects a list"), "{error}");

    let template = Template::parse("{{ .Categories }}").expect("parses");
    let error = template.render(&context).expect_err("list cannot render");
    assert!(error.reason.contains("found a list"), "{error}");

    let template = Template::parse("{{ re_replace .Categories \"a\" \"b\" }}").expect("parses");
    let error = template
        .render(&context)
        .expect_err("re_replace needs text");
    assert!(error.reason.contains("expected a string value"), "{error}");
}

#[test]
fn null_values_are_empty_in_functions() {
    let context = base_context();
    assert_eq!(render(r#"{{ join .Result.missing "," }}"#, &context), "");
    assert_eq!(
        render(r#"{{ re_replace .Result.missing "a" "b" }}"#, &context),
        ""
    );
    assert_eq!(render("{{ and .Result.missing .Keywords }}", &context), "");
    assert_eq!(
        render("{{ or .Result.missing .Keywords }}", &context),
        "big buck bunny"
    );
}

#[test]
fn nested_range_renders_each_inner_item() {
    let mut context = base_context();
    context.categories = vec!["a".to_owned(), "b".to_owned()];
    context.set_result("tags", Value::List(vec!["x".to_owned(), "y".to_owned()]));
    assert_eq!(
        render(
            "{{ range .Categories }}[{{ range .Result.tags }}{{.}}{{end}}]{{end}}",
            &context
        ),
        "[xy][xy]"
    );
}

#[test]
fn and_or_accept_lists_and_three_or_more_arguments() {
    let mut context = base_context();
    assert_eq!(
        render(
            "{{ if and .Categories .Keywords .Config.freeleech }}yes{{ else }}no{{ end }}",
            &context
        ),
        "yes"
    );
    assert_eq!(
        render(
            "{{ if or .Result.missing .Categories .Config.freeleech }}yes{{ else }}no{{ end }}",
            &context
        ),
        "yes"
    );
    assert_eq!(
        render("{{ or .Result.missing .Query.Artist .Keywords }}", &context),
        "big buck bunny"
    );
    context.categories.clear();
    assert_eq!(
        render(
            "{{ if and .Categories .Keywords .Config.freeleech }}yes{{ else }}no{{ end }}",
            &context
        ),
        "no"
    );
}

#[test]
fn re_replace_matches_are_charged_to_the_step_limit() {
    let mut context = base_context();
    context.keywords = "a".repeat(MAX_TEMPLATE_STEPS + 1);
    let template = Template::parse(r#"{{ re_replace .Keywords "a" "" }}"#).expect("parses");
    let error = template.render(&context).expect_err("too many matches");
    assert!(error.reason.contains("10000 step"), "{error}");
}

#[test]
fn re_replace_caches_compiled_regexes_per_evaluation() {
    let context = base_context();
    let repeated = r#"{{ re_replace .Keywords "a" "b" }}"#.repeat(70);
    let template = Template::parse(&repeated).expect("parses");
    assert_eq!(
        template.render(&context).expect("renders"),
        "big buck bunny".repeat(70)
    );

    let distinct = (0..=64)
        .map(|index| format!(r#"{{{{ re_replace .Keywords "p{index}" "x" }}}}"#))
        .collect::<String>();
    let template = Template::parse(&distinct).expect("parses");
    let error = template.render(&context).expect_err("too many regexes");
    assert!(error.reason.contains("64 regexes"), "{error}");
}

#[test]
fn re_replace_follows_dotnet_replacement_syntax() {
    let mut context = base_context();
    context.keywords = "abc".to_owned();
    assert_eq!(
        render(r#"{{ re_replace .Keywords "b" "[$0]" }}"#, &context),
        "a[b]c"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "b" "[$&]" }}"#, &context),
        "a[b]c"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "b" "$$" }}"#, &context),
        "a$c"
    );
    assert_eq!(
        render(
            r#"{{ re_replace .Keywords "(?P<mid>b)" "${mid}" }}"#,
            &context
        ),
        "abc"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "(b)" "$1x" }}"#, &context),
        "abxc"
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "(b)" "$9" }}"#, &context),
        "a$9c"
    );
    context.keywords = "a".to_owned();
    assert_eq!(
        render(r#"{{ re_replace .Keywords "(a)(b)?" "$2" }}"#, &context),
        ""
    );
    assert_eq!(
        render(r#"{{ re_replace .Keywords "a" "${missing}" }}"#, &context),
        "${missing}"
    );
}

#[test]
fn url_path_escape_limit_is_enforced_while_appending() {
    let mut context = base_context();
    context.keywords = " ".repeat(30_000);
    let template = Template::parse("{{ .Keywords }}").expect("parses");
    let error = template
        .render_with(&context, Escape::UrlPath)
        .expect_err("escaped output too large");
    assert!(error.reason.contains("65536"), "{error}");

    context.keywords = "a".repeat(40_000);
    let source = format!("{{{{ .Keywords }}}}{}", "+".repeat(9_000));
    let template = Template::parse(&source).expect("parses");
    let error = template
        .render_with(&context, Escape::UrlPath)
        .expect_err("rewritten literal plus output too large");
    assert!(error.reason.contains("65536"), "{error}");
}

#[test]
fn string_interpolation_nesting_depth_limit_is_enforced() {
    let mut inner = ".Keywords".to_owned();
    for _ in 0..=MAX_TEMPLATE_NESTING {
        inner = format!(r#""{{{{ {inner} }}}}""#);
    }
    let source = format!("{{{{ {inner} }}}}");
    let error = parse_error(&source);
    assert!(error.reason.contains("32 level"), "{error}");
    let offset = error.offset.expect("nesting error has an offset");
    assert!(source[offset..].starts_with("{{"), "{error}");
}

#[test]
fn download_uri_query_joins_repeated_keys_and_ignores_case() {
    let uri =
        DownloadUri::parse("https://example.test/dl?id=abc&ID=def&Name=album").expect("valid URL");
    let mut context = base_context();
    context.download_uri = Some(uri);
    assert_eq!(render("{{ .DownloadUri.Query.Id }}", &context), "abc,def");
    assert_eq!(render("{{ .DownloadUri.Query.ID }}", &context), "abc,def");
    assert_eq!(render("{{ .DownloadUri.Query.name }}", &context), "album");
}
