// Library example: sum signed integer lines from shell output_ids.
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';

export function aggregate(inputs) {
    return Object.fromEntries(Object.entries(inputs).map(([key, text]) => {
        let count = 0, total = 0n, invalid = 0;
        for (const line of text.split(/\r\n?|\n/u)) {
            if (/^[+-]?[0-9]{1,40}$/u.test(line)) {
                count++;
                total += BigInt(line);
            } else if (line) {
                invalid++;
            }
        }
        return [key, {count, sum: total.toString(), invalid}];
    }));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    console.log(JSON.stringify(aggregate(JSON.parse(readFileSync(0, 'utf8')))));
}
