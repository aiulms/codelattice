const { terminator } = require("./grammar_common");

const hexDigit = /[0-9a-fA-F]/;
const octalDigit = /[0-7]/;
const decimalDigit = /[0-9]/;
const binaryDigit = /[01]/;

const hexDigits = seq(hexDigit, repeat(choice('_', hexDigit)));
const octalDigits = seq(octalDigit, repeat(choice('_', octalDigit)));
const decimalDigits = seq(decimalDigit, repeat(choice('_', decimalDigit)));
const binaryDigits = seq(binaryDigit, repeat(choice('_', binaryDigit)));

const hexLiteral = seq('0', choice('x', 'X'), hexDigits);
const octalLiteral = seq('0', choice('o', 'O'), octalDigits);
const binaryLiteral = seq('0', choice('b', 'B'), binaryDigits);
const decimalLiteral = choice(decimalDigit, seq(/[1-9]/, repeat1(choice('_', decimalDigit))));

const intLiteral = seq(
    choice(binaryLiteral, octalLiteral, hexLiteral,decimalLiteral),
    optional(/[iu](8|16|32|64)/),
);

const decimalExponent = seq(choice('e', 'E'), optional(choice('+', '-')), decimalDigits);
const decimalFloatLiteral = seq(
    choice(
        seq(decimalLiteral, decimalExponent),
        seq(decimalLiteral, '.', decimalDigits, optional(decimalExponent)),
        seq('.', decimalDigits, optional(decimalExponent)),
    ),
    optional(/[fF](16|32|64)/),
);

const hexExponent = seq(choice('p', 'P'), optional(choice('+', '-')), decimalDigits);
const hexMantissa = choice(
    seq(hexDigits),
    seq(hexDigits, '.', hexDigits),
    seq('.', hexDigits),
);
const hexFloatLiteral = seq('0', choice('x', 'X'), hexMantissa, hexExponent);

const floatLiteral = choice(decimalFloatLiteral, hexFloatLiteral);

const uniCharacterLiteral = seq('\\u{', /[0-9a-fA-F]{1,8}/, '}');
const escapedIdentifier = /\\[tbrn'"\\fv0\$]/;

const runeLiteral = choice(
    seq('r\'', choice(/[^'\\]/, uniCharacterLiteral, escapedIdentifier), '\''),
    seq('r"', choice(/[^"\\]/, uniCharacterLiteral, escapedIdentifier), '"'),
);

const singleCharByte = /[\u0000-\u0009\u000B\u000C\u000E-\u0021\u0023-\u0026\u0028-\u005B\u005D-\u007F]/;
const byteEscapedIdentifier = /\\[tbrn'"\\fv0]/;
const hexCharByte = seq('\\u{', choice(hexDigit, seq(hexDigit, hexDigit)), '}');

module.exports = function ($) {
    return {
        _literal: $ => choice(
            $.integerLiteral,
            $.floatLiteral,
            $.runeLiteral,
            $.byteLiteral,
            $.booleanLiteral,
            $.stringLiteral,
            $.unitLiteral
        ),

        //整数
        integerLiteral: _ => token(intLiteral),
        //浮点数
        floatLiteral: _ => token(floatLiteral),
        runeLiteral: _ => token(runeLiteral),
        // 字节字符必须是单 token；拆成 b + string 在调用/数组上下文会误报。
        byteLiteral: _ => token(choice(
            seq("b'", choice(singleCharByte, '"', byteEscapedIdentifier, hexCharByte), "'"),
            seq('b"', choice(singleCharByte, "'", byteEscapedIdentifier, hexCharByte), '"'),
        )),
        booleanLiteral: _ => token(choice('true', 'false')),

        stringLiteral: $ => choice(
            $._lineStringLiteral,
            $._multiLineStringLiteral,
            $._multiLineRawStringLiteral,
        ),

        _lineStringLiteral: $ => choice(
            seq(
                '\'',
                repeat(choice(
                    /[^'\\]/,  //去掉不应包含的字符
                    uniCharacterLiteral,
                    escapedIdentifier,
                    $.inlineExpression
                )),
                '\''
            ),
            seq(
                '"',
                repeat(choice(
                    /[^"\\]/,  //去掉不应包含的字符
                    uniCharacterLiteral,
                    escapedIdentifier,
                    $.inlineExpression
                )),
                '"'
            ),
        ),

        inlineExpression: $ => seq(
            '${',
            $._expression, repeat(seq(repeat1(';'), $._expression)),
            '}'
        ),

        _multiLineStringLiteral: $ => seq(
            seq('"""', /\r?\n/),
            repeat(choice(
                /[^\\]/,
                uniCharacterLiteral,
                escapedIdentifier,
                $.inMultiLineStringExpression
            )),
            '"""',
        ),

        inMultiLineStringExpression: $ => seq(
            '${',
            optional(seq(
                $._expression,
                repeat(seq(repeat(terminator), $._expression)),
            )),
            '}'
        ),

        _multiLineRawStringLiteral: $ => seq(
            $._multiLineRawStringStart,
            optional($._multiLineRawStringContent),
            $._multiLineRawStringEND
        ),

        unitLiteral: _ => seq('(', ')'),
    }
}
